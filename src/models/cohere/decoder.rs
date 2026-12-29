//! Equivalent to TalkMate's cohere-context converter, writing just the
//! second set of Q8_0 matrices. Never interpret the PyTorch pickle. The
//! checksum pins the order and shapes of its uncompressed float storages.

use anyhow::{ensure, Context, Result};
use llama_cpp_sys_2 as gg;
use std::ffi::CString;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::ptr;
use zip::ZipArchive;

struct Header {
    base: *mut gg::gguf_context,
    tensors: *mut gg::ggml_context,
    output: *mut gg::gguf_context,
}

impl Drop for Header {
    fn drop(&mut self) {
        unsafe {
            gg::gguf_free(self.output);
            gg::ggml_free(self.tensors);
            gg::gguf_free(self.base);
        }
    }
}

struct Matrix {
    offset: u64,
    rows: usize,
    cols: usize,
}

impl Header {
    fn open(path: &Path) -> Result<Self> {
        let path = CString::new(path.to_str().context("model path")?)?;
        let mut tensors = ptr::null_mut();
        let params = gg::gguf_init_params {
            no_alloc: true,
            ctx: &mut tensors,
        };
        // Only metadata is read here. Header owns the three contexts.
        unsafe {
            let base = gg::gguf_init_from_file(path.as_ptr(), params);
            ensure!(
                !base.is_null() && !tensors.is_null(),
                "invalid Cohere header"
            );
            Ok(Self {
                base,
                tensors,
                output: gg::gguf_init_empty(),
            })
        }
    }

    fn add(&self, name: &str) -> Result<Matrix> {
        let key = CString::new(name)?;
        // gguf_add_tensor copies the descriptor, not the matrix data.
        unsafe {
            let id = gg::gguf_find_tensor(self.base, key.as_ptr());
            let t = gg::ggml_get_tensor(self.tensors, key.as_ptr());
            ensure!(id >= 0 && !t.is_null(), "missing {name}");
            let [cols, rows, z, w] = (*t).ne;
            ensure!(
                (*t).type_ == gg::GGML_TYPE_Q8_0
                    && z == 1
                    && w == 1
                    && (1..=3072).contains(&cols)
                    && cols % 32 == 0
                    && (1..=16384).contains(&rows),
                "unexpected {name}"
            );
            gg::gguf_add_tensor(self.output, t);
            let offset =
                gg::gguf_get_data_offset(self.base) + gg::gguf_get_tensor_offset(self.base, id);
            Ok(Matrix {
                offset: offset as u64,
                rows: rows as usize,
                cols: cols as usize,
            })
        }
    }

    fn write(&self, file: &mut File) -> Result<()> {
        unsafe {
            let mut buf = vec![0u8; gg::gguf_get_meta_size(self.output)];
            gg::gguf_get_meta_data(self.output, buf.as_mut_ptr().cast());
            file.write_all(&buf)?;
        }
        Ok(())
    }
}

type Adapter = ZipArchive<Cursor<Vec<u8>>>;

fn floats(zip: &mut Adapter, index: usize, count: usize) -> Result<Vec<f32>> {
    let mut entry = zip.by_name(&format!("weights.pt/data/{index}"))?;
    ensure!(entry.size() == count as u64 * 4, "wrong adapter shape");
    let mut bytes = vec![0; count * 4];
    entry.read_exact(&mut bytes)?;
    Ok(bytes
        .chunks_exact(4)
        .map(|v| f32::from_le_bytes(v.try_into().unwrap()))
        .collect())
}

pub(super) fn build(path: &Path, data: Vec<u8>, output: &mut File) -> Result<()> {
    let mut zip = ZipArchive::new(Cursor::new(data))?;
    let mut base = File::open(path)?;
    let header = Header::open(path)?;
    let embedding = header.add("dec.embed.token.weight")?;
    let mut matrices = Vec::new();
    // Training order in the verified Diarize v2.3 checkpoint.
    for layer in 0..8 {
        for projection in [
            "self_attn.q",
            "self_attn.k",
            "self_attn.v",
            "self_attn.out",
            "cross_attn.q",
            "cross_attn.k",
            "cross_attn.v",
            "cross_attn.out",
            "ffn.gate_proj",
            "ffn.up_proj",
            "ffn.down_proj",
        ] {
            matrices.push(header.add(&format!("dec.blocks.{layer}.{projection}.weight"))?);
        }
    }
    header.write(output)?;

    // A Q8_0 block stores 32 signed bytes and a half-precision scale.
    // ggml_init (via the GGUF reader) initializes the conversion tables.
    let traits = unsafe { &*gg::ggml_get_type_traits(gg::GGML_TYPE_Q8_0) };
    let decode = traits.to_float.context("Q8_0 decoder")?;
    let encode = traits.from_float_ref.context("Q8_0 encoder")?;
    let read = |base: &mut File, m: &Matrix| -> Result<Vec<u8>> {
        let mut bytes = vec![0u8; m.cols * m.rows / 32 * 34];
        ensure!(
            bytes.as_ptr().cast::<u16>().is_aligned() && bytes.len() % 32 == 0,
            "unaligned Q8_0"
        );
        base.seek(SeekFrom::Start(m.offset))?;
        base.read_exact(&mut bytes)?;
        Ok(bytes)
    };

    // Only the <|startofcontext|> row (token 7 in this pinned model) changes.
    let mut tokens = read(&mut base, &embedding)?;
    let row = floats(&mut zip, 0, embedding.cols)?;
    ensure!(embedding.rows > 7, "missing context token");
    let start = 7 * embedding.cols / 32 * 34;
    unsafe {
        encode(
            row.as_ptr(),
            tokens[start..].as_mut_ptr().cast(),
            row.len() as i64,
        )
    };
    output.write_all(&tokens)?;

    // Rank 32, alpha 64: W' = W + 2 B A. One matrix at a time keeps memory bounded.
    const RANK: usize = 32;
    for (i, m) in matrices.iter().enumerate() {
        let a = floats(&mut zip, 2 * i + 1, RANK * m.cols)?;
        let b = floats(&mut zip, 2 * i + 2, m.rows * RANK)?;
        let mut bytes = read(&mut base, m)?;
        let mut weights = vec![0f32; m.rows * m.cols];
        // All three matrices are contiguous row-major arrays with disjoint
        // storage. Each Q8_0 buffer has exactly one block per 32 floats.
        unsafe {
            decode(
                bytes.as_ptr().cast(),
                weights.as_mut_ptr(),
                weights.len() as i64,
            );
            matrixmultiply::sgemm(
                m.rows,
                RANK,
                m.cols,
                2.0,
                b.as_ptr(),
                RANK as isize,
                1,
                a.as_ptr(),
                m.cols as isize,
                1,
                1.0,
                weights.as_mut_ptr(),
                m.cols as isize,
                1,
            );
            encode(
                weights.as_ptr(),
                bytes.as_mut_ptr().cast(),
                weights.len() as i64,
            );
        }
        output.write_all(&bytes)?;
    }
    Ok(())
}
