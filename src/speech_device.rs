//! Which device runs each speech model on Windows and Linux: the processor
//! or the graphics card.
//!
//! The graphics card is only sometimes faster: discrete ones win clearly, weak
//! integrated ones often lose (an Intel UHD 630 ran Parakeet 4x slower than
//! its own laptop's processor). So a model's first load times a few fixed
//! clips on both and saves the winner in a file beside the model. Removing the
//! model removes that file, so a model that is downloaded again is tested
//! again.

use std::io::Cursor;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{ensure, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    Cpu,
    Gpu,
}

/// What the choice file records. A test marks itself running first, so one
/// that never finished is seen on the next load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Device(Device),
    /// The test started `attempts` times without finishing.
    Testing {
        attempts: u8,
    },
}

/// A faulty graphics driver can stop the whole program instead of failing, and
/// a graphics card without room for the model fails to load it. Two unfinished
/// tests in a row settle on the processor; one is retried, as the server may
/// have been stopped mid-test or the graphics card been busy.
const MAX_UNFINISHED_TESTS: u8 = 2;

impl Choice {
    fn name(self) -> String {
        match self {
            Self::Device(Device::Cpu) => "cpu".into(),
            Self::Device(Device::Gpu) => "gpu".into(),
            Self::Testing { attempts } => format!("testing {attempts}"),
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "cpu" => Some(Self::Device(Device::Cpu)),
            "gpu" => Some(Self::Device(Device::Gpu)),
            _ => value
                .strip_prefix("testing ")?
                .parse()
                .ok()
                .map(|attempts| Self::Testing { attempts }),
        }
    }
}

/// Loads a model on the faster device for this computer: tests both once, and
/// reuses the choice saved in `choice_file` after. `open` loads the model on a
/// device; `decode` transcribes a clip with what `open` loaded.
pub fn load<E>(
    choice_file: &Path,
    gpu_available: bool,
    verify_english: bool,
    open: impl Fn(Device) -> Result<E>,
    decode: impl Fn(&mut E, &[f32]) -> Result<String>,
) -> Result<E> {
    if !gpu_available {
        return open(Device::Cpu);
    }
    match read_choice(choice_file) {
        Some(Choice::Device(device)) => open_with_fallback(&open, device),
        Some(Choice::Testing { attempts }) if attempts >= MAX_UNFINISHED_TESTS => {
            log::warn!("the speech device test never finished; choosing the processor");
            write_choice(choice_file, Choice::Device(Device::Cpu));
            open(Device::Cpu)
        }
        Some(Choice::Testing { attempts }) => {
            test(choice_file, attempts + 1, verify_english, open, decode)
        }
        None => test(choice_file, 1, verify_english, open, decode),
    }
}

/// A graphics card failure (its memory taken by another model, its driver
/// removed) falls back to the processor for this load only; the saved choice
/// stays, so the graphics card is used again once it is free.
fn open_with_fallback<E>(open: &impl Fn(Device) -> Result<E>, device: Device) -> Result<E> {
    match open(device) {
        Err(error) if device == Device::Gpu => {
            log::warn!("the speech model did not load on the graphics card; using the processor this time: {error:#}");
            open(Device::Cpu)
        }
        result => result,
    }
}

/// Times both devices on the same clips and saves the winner. The model loads
/// on one after the other, so only one copy is in memory at a time; when the
/// graphics card wins it is loaded once more, only on this first run.
fn test<E>(
    choice_file: &Path,
    attempts: u8,
    verify_english: bool,
    open: impl Fn(Device) -> Result<E>,
    decode: impl Fn(&mut E, &[f32]) -> Result<String>,
) -> Result<E> {
    log::info!("timing speech on the processor and the graphics card (once per model)");
    write_choice(choice_file, Choice::Testing { attempts });

    let gpu_time = match open(Device::Gpu) {
        Ok(mut gpu) => match measure(verify_english, |samples| decode(&mut gpu, samples)) {
            Ok(times) => Some(times),
            Err(error) => {
                log::warn!(
                    "the graphics card could not be timed; choosing the processor: {error:#}"
                );
                None
            }
        },
        // Possibly temporary, such as another model holding the graphics
        // card's memory: use the processor now. The unfinished mark stays, so
        // the next load tests again, up to the limit for unfinished tests.
        Err(error) => {
            log::warn!("the speech model did not load on the graphics card; using the processor this time: {error:#}");
            return open(Device::Cpu);
        }
    };

    let mut cpu = match open(Device::Cpu) {
        Ok(cpu) => cpu,
        Err(error) if gpu_time.is_some() => {
            log::warn!("the speech model did not load on the processor; choosing the graphics card: {error:#}");
            let gpu = open(Device::Gpu)?;
            write_choice(choice_file, Choice::Device(Device::Gpu));
            return Ok(gpu);
        }
        Err(error) => return Err(error),
    };
    let Some(gpu_time) = gpu_time else {
        write_choice(choice_file, Choice::Device(Device::Cpu));
        return Ok(cpu);
    };
    let use_gpu = match measure(verify_english, |samples| decode(&mut cpu, samples)) {
        Ok(cpu_time) => {
            let use_gpu = gpu_wins(&cpu_time, &gpu_time);
            log::info!(
                "speech device test medians: gpu {gpu_time:?}, cpu {cpu_time:?} -> {}",
                if use_gpu { "gpu" } else { "cpu" }
            );
            use_gpu
        }
        // The graphics card finished the same clips in the time allowed, so a
        // processor that could not is slower still. Qwen3-ASR on most
        // processors ends here.
        Err(error) => {
            log::info!(
                "the processor did not finish the test ({error:#}); choosing the graphics card"
            );
            true
        }
    };

    if use_gpu {
        drop(cpu);
        match open(Device::Gpu) {
            Ok(gpu) => {
                write_choice(choice_file, Choice::Device(Device::Gpu));
                Ok(gpu)
            }
            Err(error) => {
                log::warn!("the speech model did not load on the graphics card again; using the processor this time: {error:#}");
                open(Device::Cpu)
            }
        }
    } else {
        write_choice(choice_file, Choice::Device(Device::Cpu));
        Ok(cpu)
    }
}

fn read_choice(choice_file: &Path) -> Option<Choice> {
    let value = std::fs::read_to_string(choice_file).ok()?;
    Choice::parse(value.trim())
}

fn write_choice(choice_file: &Path, choice: Choice) {
    if let Err(error) = std::fs::write(choice_file, choice.name()) {
        // At worst the test runs again on the next load.
        log::warn!("the speech device choice could not be saved: {error}");
    }
}

// The timing itself: a small, fixed set of clips, never a user's audio.

const REPEATS: usize = 3;
const SPEEDUP_REQUIRED: f64 = 1.15;
/// Stops between decodes when this computer is too busy or too slow for a
/// useful comparison.
const MEASUREMENT_BUDGET: Duration = Duration::from_secs(20);

struct Clip {
    wav: &'static [u8],
    words: &'static [&'static str],
}

const CLIPS: [Clip; 3] = [
    Clip {
        wav: include_bytes!("../resources/device-test/short.wav"),
        words: &["where", "brother", "now"],
    },
    Clip {
        wav: include_bytes!("../resources/device-test/medium.wav"),
        words: &["apostle", "middle", "gospel"],
    },
    Clip {
        wav: include_bytes!("../resources/device-test/long.wav"),
        words: &["christmas", "beef", "mind"],
    },
];

fn samples(wav: &[u8]) -> Result<Vec<f32>> {
    let mut reader = hound::WavReader::new(Cursor::new(wav))?;
    let spec = reader.spec();
    ensure!(spec.channels == 1 && spec.sample_rate == 16_000 && spec.bits_per_sample == 16);
    reader
        .samples::<i16>()
        .map(|s| Ok(f32::from(s?) / 32768.0))
        .collect()
}

/// A sanity check, not an accuracy ranking: broken or empty output must never
/// win because it finishes quickly. One missed word is allowed.
fn check_transcript(text: &str, clip: &Clip) -> Result<()> {
    let text = text.to_lowercase();
    let words: Vec<_> = text.split(|c: char| !c.is_alphabetic()).collect();
    ensure!(
        clip.words
            .iter()
            .filter(|word| words.contains(word))
            .count()
            >= 2,
        "the device test returned an unusable transcript"
    );
    Ok(())
}

/// Warms each length, then takes three interleaved measurements. The median
/// reduces the influence of one busy moment without making the test longer.
fn measure(
    verify_english: bool,
    mut decode: impl FnMut(&[f32]) -> Result<String>,
) -> Result<[Duration; 3]> {
    let started = Instant::now();
    let audio = CLIPS
        .iter()
        .map(|clip| samples(clip.wav))
        .collect::<Result<Vec<_>>>()?;
    let mut run = |index: usize| -> Result<Duration> {
        ensure!(
            started.elapsed() < MEASUREMENT_BUDGET,
            "the device test took too long"
        );
        let start = Instant::now();
        let text = decode(&audio[index])?;
        let elapsed = start.elapsed();
        // A community model may speak no English. Its timings still
        // count if the decode succeeded.
        if verify_english {
            check_transcript(&text, &CLIPS[index])?;
        }
        ensure!(
            started.elapsed() < MEASUREMENT_BUDGET,
            "the device test took too long"
        );
        Ok(elapsed)
    };
    for i in 0..CLIPS.len() {
        run(i)?;
    }
    let mut timings = [[Duration::ZERO; REPEATS]; 3];
    for round in 0..REPEATS {
        for (i, clip) in timings.iter_mut().enumerate() {
            clip[round] = run(i)?;
        }
    }
    Ok(timings.map(|mut times| {
        times.sort();
        times[REPEATS / 2]
    }))
}

/// The processor stays unless the graphics card is clearly faster overall and
/// slower at no length.
fn gpu_wins(cpu: &[Duration; 3], gpu: &[Duration; 3]) -> bool {
    cpu.iter().chain(gpu).all(|time| !time.is_zero())
        && gpu.iter().zip(cpu).all(|(gpu, cpu)| gpu <= cpu)
        && cpu.iter().sum::<Duration>().as_secs_f64()
            >= gpu.iter().sum::<Duration>().as_secs_f64() * SPEEDUP_REQUIRED
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// Loads a fake model, whose graphics card (when `gpu_loads`) transcribes
    /// the clips faster than its processor. Returns the device it ended on.
    fn run(choice_file: &Path, gpu_loads: bool) -> Result<Device> {
        let opened = Cell::new(None);
        load(
            choice_file,
            true,
            true,
            |device| {
                opened.set(Some(device));
                if device == Device::Gpu && !gpu_loads {
                    anyhow::bail!("out of video memory");
                }
                Ok(device)
            },
            |device, samples| {
                let ms = match device {
                    Device::Gpu => 1,
                    Device::Cpu => samples.len() as u64 / 1600,
                };
                std::thread::sleep(Duration::from_millis(ms));
                Ok(match samples.len() {
                    0..48_000 => "where is my brother now",
                    48_000..112_000 => "the apostle of the middle classes gospel",
                    _ => "christmas and roast beef come to mind",
                }
                .into())
            },
        )?;
        Ok(opened.get().unwrap())
    }

    #[test]
    fn a_failed_graphics_card_load_is_retried_once_before_settling_on_the_processor() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("a.device");
        assert_eq!(run(&file, false).unwrap(), Device::Cpu);
        assert_eq!(read_choice(&file), Some(Choice::Testing { attempts: 1 }));
        assert_eq!(run(&file, false).unwrap(), Device::Cpu);
        // Two unfinished tests: the processor, even now that the card loads.
        assert_eq!(run(&file, true).unwrap(), Device::Cpu);
        assert_eq!(read_choice(&file), Some(Choice::Device(Device::Cpu)));

        let file = directory.path().join("b.device");
        assert_eq!(run(&file, false).unwrap(), Device::Cpu);
        assert_eq!(run(&file, true).unwrap(), Device::Gpu);
        assert_eq!(read_choice(&file), Some(Choice::Device(Device::Gpu)));
        // A saved graphics card choice that fails to load falls back for
        // that load only.
        assert_eq!(run(&file, false).unwrap(), Device::Cpu);
        assert_eq!(read_choice(&file), Some(Choice::Device(Device::Gpu)));
    }

    #[test]
    fn the_graphics_card_needs_a_clear_gain_and_no_slower_length() {
        let ms = |values: [u64; 3]| values.map(Duration::from_millis);
        let cpu = ms([100, 300, 600]);
        assert!(!gpu_wins(&cpu, &cpu));
        assert!(!gpu_wins(&cpu, &ms([95, 290, 590])));
        assert!(!gpu_wins(&cpu, &ms([110, 200, 300])));
        assert!(gpu_wins(&cpu, &ms([80, 240, 480])));
        assert!(!gpu_wins(&cpu, &ms([0, 0, 0])));
    }

    #[test]
    fn each_length_is_warmed_then_measured_three_times_and_must_be_understood() {
        let mut calls = [0; 3];
        measure(true, |audio| {
            let index = match audio.len() {
                0..48_000 => 0,
                48_000..112_000 => 1,
                _ => 2,
            };
            calls[index] += 1;
            Ok(CLIPS[index].words.join(" "))
        })
        .unwrap();
        assert_eq!(calls, [4; 3]);
        assert!(measure(true, |_| Ok(String::new())).is_err());
        assert!(measure(false, |_| Ok("こんにちは".into())).is_ok());
        assert!(measure(false, |_| anyhow::bail!("failed decode")).is_err());
        assert!(check_transcript("Where's my brother now?", &CLIPS[0]).is_ok());
        assert!(check_transcript("unrelated repeated words", &CLIPS[0]).is_err());
    }
}
