# ServeMate's transcribe-cpp-sys patch

Source: crates.io `transcribe-cpp-sys` 0.6.0 (transcribe.cpp and its ggml),
MIT licensed. The upstream source and licenses are preserved here.

Cohere Transcribe 2 (`src/arch/cohere_v2`) accepts English vocabulary on
imports with a second set of decoder matrices named `context.dec.*`.
For the built-in full model, ServeMate also supports a separate
`.context-v2.3` GGUF with just the adapted `dec.*` matrices. The bundled
server builds this file locally from a verified adapter download.
TalkMate's `scripts/cohere-context/convert_gguf.py` builds them with
[Diarize Context v2.3](https://huggingface.co/diarize-io/cohere-transcribe-2.0-context-lora).
The original decoder handles other languages, automatic detection and
requests without hints. An empty, truncated or looping result retries on
that decoder before word alignment, reusing the encoded audio.

Fluid Speech Pro is Parakeet TDT 0.6B v3 with one extra block between the
subsampling (`pre_encode`) and the first Conformer layer:
`x + Linear(GELU(DepthwiseConv1d(Linear(LayerNorm(x)))))`. Upstream
transcribe.cpp has no such block, so it would run the model without it.

Parakeet changes (`src/arch/parakeet`):

- `weights.h` / `weights.cpp`: optional `stt.parakeet.encoder.pre_block_kernel`
  and `pre_block_dim` KVs (INT32; 0 or absent means no block) and the
  `enc.pre_block.{norm,down,mix,up}.{weight,bias}` tensors they require.
- `encoder.cpp`: `build_pre_block`, applied after `pre_encode` and before
  xscaling in the offline encoder, for whole utterances. Batches of differing
  lengths and padded buffered chunks are rejected, since its depthwise
  convolution would mix padding into real frames; so is the streaming encoder,
  which would need a cache across chunks. ServeMate decodes one window at a time.

Qwen3-ASR changes (`src/arch/qwen3_asr/model.cpp`):
- Reson8's Rumble 2 Flash, a Qwen3-ASR fine-tune, expects
  `<digits><nofiller><verbatim>` at the start of its system message, as its chat
  template writes by default. Without them, its English WER rose from 13.1% to
  14.3% on 300 EdAcc clips. `encode_system_context` sends them, before the
  vocabulary, when the tokenizer has all three; other Qwen3-ASR models have none
  and are unchanged.
- `init_context` pre-allocates the KV cache at `min(1024, ceiling)` instead of a
  hardcoded `2048`, matching `run()`'s `max_n_kv = 1024` Metal flash-attn floor
  and still auto-growing up to `ceiling` on longer clips (~112 MiB less RAM/VRAM
  on Qwen3-ASR 1.7B).

Build change (`bindings/rust/sys/build.rs`): the short Windows build junction is
named from the real output path, so one target folder reached through different
`subst` drive letters keeps one CMake build tree.

Parakeet vocabulary, from Hex's fork of transcribe.cpp
(https://github.com/anomalyco/transcribe.cpp, rev
`5c01a045f55ba0068b61f1a82a2628aa7bf8919f`, MIT). It replaces upstream's
phrase boost for the TDT and RNN-T heads. A TDT decode stays greedy; then each
word span that sounds like a vocabulary term is scored again as the term, over
the same audio. The term replaces the span when it scores at most `boost` nats
per piece worse (default 1.5). Terms of 3 or 4 letters are not matched by sound.
Taken unchanged from that rev:

- `src/arch/parakeet/vocabulary.h`, `vocabulary.cpp` (new), `decoder.h`,
  `decoder.cpp`, `parakeet.h`, `src/transcribe-asr.cpp`, `src/CMakeLists.txt`.
- `include/transcribe/parakeet.h` (the optional
  `transcribe_parakeet_vocabulary_ext`), with the `include/transcribe.abihash`
  and `bindings/rust/sys/src/transcribe_sys.rs` regenerated for it.
- `tests/parakeet_vocabulary_unit.cpp`.

Adapted: `src/arch/parakeet/model.cpp` has that commit's changes, without the
fork's debug dumps of its own pre-Conformer block (ours is above).
`tests/CMakeLists.txt` is ours and builds only that test and the one below;
Cargo never builds them:

```sh
cmake -S . -B build -DTRANSCRIBE_BUILD_EXAMPLES=OFF
cmake --build build --target transcribe_parakeet_vocabulary_unit transcribe_tokenizer_sentencepiece_unit
ctest --test-dir build
```

Tokenizer change (`src/transcribe-tokenizer.cpp`), ours: each vocabulary term is
encoded on every request, and `encode_sentencepiece_bpe` rebuilt a lookup of all
the model's pieces each time (0.4-0.7 ms a term for Fluid Speech Pro). Over the
whole vocabulary it now uses the lookup made by `load()`; a range of ids
(Canary's languages) still builds its own. The ids are the same, which
`tests/tokenizer_sentencepiece_unit.cpp` checks.

The `transcribe-cpp` crate stays crates.io 0.6.0: its `RunOptions::vocabulary`
reaches this code, with the default boost. The extension's other options
(boost, sounds-like spellings, terms seen on screen) need the fork's crate, and
are unused.

GGUFs without the KVs load and run exactly as before, and so does a decode
without vocabulary terms. Remove this Cargo patch when an upstream release
provides the block, the control tokens and the vocabulary change.
