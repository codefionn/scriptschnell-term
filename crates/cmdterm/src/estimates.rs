//! Estimates of what `control run` commands use, learned from past runs.
//!
//! Every finished run adds its command line, with secrets removed
//! ([`redact`]), its peak memory where the app could watch its processes,
//! its CPU time and its wall time to a table in the state directory
//! (`estimates.json`). A new command gets the numbers of the most similar
//! past ones, compared by sentence embeddings from all-MiniLM-L6-v2, which
//! the app bundles and runs on the GPU or the CPU (`estimates.device`).
//! Without the model, as in development builds, hashed words and trigrams
//! stand in for it. The control socket uses the estimates to stagger runs.

mod bert;
mod gpu;
pub mod redact;
mod table;
mod tokenizer;

pub use crate::state::EstimateDevice as Device;
pub use table::{Estimate, Run};

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// The model's directory name and id in the table.
pub const MODEL: &str = "all-MiniLM-L6-v2";
/// The id of the stand-in embeddings.
const HASHED: &str = "hashed-v1";
/// Dimensions of both.
const DIMS: usize = bert::HIDDEN;
/// A worker without jobs for this long frees the model and ends.
const IDLE: Duration = Duration::from_secs(300);
/// How long an estimate waits for its embedding, loading included.
const ANSWER_WITHIN: Duration = Duration::from_secs(20);
/// Commands embedded between two looks at the table while indexing.
const INDEX_BATCH: usize = 32;

/// What computes embeddings now, for the settings page.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Engine {
    /// Nothing loaded: no command ran since the start or the last idle.
    #[default]
    Idle,
    Gpu(String),
    Cpu,
    /// The GPU was asked for or chosen and failed, with why.
    CpuAfterGpu(String),
    /// The model is not installed.
    Hashed,
}

/// The table and its embeddings for one state directory.
pub struct Estimates {
    path: PathBuf,
    table: Mutex<Option<table::Table>>,
    config: Mutex<(bool, Device)>,
    worker: Mutex<Option<Sender<Job>>>,
    engine: Mutex<Engine>,
    me: Weak<Estimates>,
}

enum Job {
    Embed(String, Sender<(String, Vec<f32>)>),
    Record(Run),
    Index,
    /// The device changed: load again on the next job.
    Reset,
}

impl Estimates {
    /// The estimates of `state_dir`, shared by everything in the process
    /// that asks for the same directory.
    pub fn shared(state_dir: &Path) -> Arc<Self> {
        static ALL: Mutex<Option<HashMap<PathBuf, Arc<Estimates>>>> = Mutex::new(None);
        let path = state_dir.join("estimates.json");
        let mut all = ALL.lock().unwrap_or_else(|p| p.into_inner());
        (all.get_or_insert_with(HashMap::new).entry(path.clone()))
            .or_insert_with(|| {
                Arc::new_cyclic(|me| Self {
                    path,
                    table: Mutex::new(None),
                    // Until the settings say otherwise: tests never touch
                    // the GPU.
                    config: Mutex::new((true, Device::Cpu)),
                    worker: Mutex::new(None),
                    engine: Mutex::new(Engine::Idle),
                    me: me.clone(),
                })
            })
            .clone()
    }

    pub fn configure(&self, enabled: bool, device: Device) {
        let old = std::mem::replace(&mut *lock(&self.config), (enabled, device));
        if old.1 != device {
            self.send(Job::Reset);
        }
    }

    pub fn enabled(&self) -> bool {
        lock(&self.config).0
    }

    pub fn engine(&self) -> Engine {
        lock(&self.engine).clone()
    }

    /// The commands the table holds.
    pub fn count(&self) -> usize {
        self.with_table(|t| t.len())
    }

    /// Empties the table and deletes its file.
    pub fn clear(&self) -> std::io::Result<()> {
        let mut table = lock(&self.table);
        let model = table.as_ref().map(|t| t.model.clone()).unwrap_or_default();
        let mut empty = table::Table::default();
        empty.use_model(&model);
        *table = Some(empty);
        match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// What `command`, with its secrets already removed, will likely use
    /// when it runs in `project` in a terminal of `kind`. Blocks while the
    /// model loads. `None` when estimates are off, nothing similar ran
    /// yet, or the embedding took too long.
    pub fn estimate(&self, command: &str, project: &str, kind: &str) -> Option<Estimate> {
        if !self.enabled() || command.is_empty() {
            return None;
        }
        let (send, receive) = mpsc::channel();
        self.send(Job::Embed(command.to_owned(), send));
        let (model, vector) = receive.recv_timeout(ANSWER_WITHIN).ok()?;
        self.with_table(|t| {
            if t.model != model {
                t.use_model(&model);
                self.send(Job::Index);
            }
            t.estimate(&vector, project, kind)
        })
    }

    /// Adds a finished run to the table, in the background.
    pub fn record(&self, run: Run) {
        if self.enabled() && !run.command.is_empty() {
            self.send(Job::Record(run));
        }
    }

    fn with_table<T>(&self, f: impl FnOnce(&mut table::Table) -> T) -> T {
        let mut table = lock(&self.table);
        f(table.get_or_insert_with(|| table::Table::load(&self.path)))
    }

    fn send(&self, job: Job) {
        let mut worker = lock(&self.worker);
        let job = match worker.as_ref() {
            Some(w) => match w.send(job) {
                Ok(()) => return,
                Err(mpsc::SendError(job)) => job,
            },
            None => job,
        };
        if matches!(job, Job::Reset) {
            return;
        }
        let (send, receive) = mpsc::channel();
        let _ = send.send(job);
        let me = self.me.clone();
        let spawned = std::thread::Builder::new()
            .name("cmdterm-estimates".into())
            .spawn(move || work(&me, &receive));
        *worker = spawned.is_ok().then_some(send);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

/// The worker: embeds, records and indexes until it idles out.
fn work(me: &Weak<Estimates>, jobs: &Receiver<Job>) {
    let mut backend: Option<Backend> = None;
    loop {
        let job = match jobs.recv_timeout(IDLE) {
            Ok(job) => job,
            Err(RecvTimeoutError::Timeout) => {
                if let Some(this) = me.upgrade() {
                    let mut worker = lock(&this.worker);
                    // A job may have come in meanwhile; take it first.
                    if let Ok(job) = jobs.try_recv() {
                        drop(worker);
                        handle(&this, &mut backend, job);
                        continue;
                    }
                    *worker = None;
                    *lock(&this.engine) = Engine::Idle;
                }
                return;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let Some(this) = me.upgrade() else { return };
        handle(&this, &mut backend, job);
    }
}

fn handle(this: &Estimates, backend: &mut Option<Backend>, job: Job) {
    if matches!(job, Job::Reset) {
        *backend = None;
        *lock(&this.engine) = Engine::Idle;
        return;
    }
    let device = lock(&this.config).1;
    let backend = backend.get_or_insert_with(|| {
        let (backend, engine) = Backend::load(device);
        *lock(&this.engine) = engine;
        backend
    });
    match job {
        Job::Embed(text, reply) => {
            let vector = backend.embed(&text, &this.engine);
            let _ = reply.send((backend.id().to_owned(), vector));
        }
        Job::Record(run) => {
            let vector = backend.embed(&run.command, &this.engine);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let reindex = this.with_table(|t| {
                let reindex = t.model != backend.id();
                t.use_model(backend.id());
                t.record(&run, Some(vector), now);
                let _ = t.save(&this.path);
                reindex
            });
            if reindex {
                index(this, backend);
            }
        }
        Job::Index => index(this, backend),
        Job::Reset => unreachable!("handled above"),
    }
}

/// Embeds the commands of the table that have none, a batch at a time, so
/// estimates and records get the table in between.
fn index(this: &Estimates, backend: &mut Backend) {
    loop {
        let todo = this.with_table(|t| {
            t.use_model(backend.id());
            t.unembedded()
        });
        if todo.is_empty() {
            this.with_table(|t| {
                let _ = t.save(&this.path);
            });
            return;
        }
        let done: Vec<(usize, String, Vec<f32>)> = (todo.into_iter().take(INDEX_BATCH))
            .map(|(i, command)| {
                let vector = backend.embed(&command, &this.engine);
                (i, command, vector)
            })
            .collect();
        let model = backend.id().to_owned();
        this.with_table(|t| {
            if t.model == model {
                for (i, command, vector) in done {
                    t.set_vector(i, &command, vector);
                }
            }
        });
    }
}

enum Backend {
    Model(Box<Model>),
    Hashed,
}

struct Model {
    weights: bert::Weights,
    tokenizer: tokenizer::Tokenizer,
    gpu: Option<gpu::Gpu>,
}

impl Backend {
    fn load(device: Device) -> (Self, Engine) {
        let Some(files) = model_files() else {
            return (Self::Hashed, Engine::Hashed);
        };
        let loaded = (|| -> Result<_, String> {
            let vocab = std::fs::read_to_string(&files.vocab)
                .map_err(|e| format!("{}: {e}", files.vocab.display()))?;
            let tokenizer = tokenizer::Tokenizer::new(&vocab)?;
            let weights = bert::Weights::load(&files.weights)?;
            Ok((tokenizer, weights))
        })();
        let (tokenizer, weights) = match loaded {
            Ok(loaded) => loaded,
            Err(error) => {
                eprintln!("scriptschnell-term: the estimates model did not load: {error}");
                return (Self::Hashed, Engine::Hashed);
            }
        };
        let (gpu, engine) = match device {
            Device::Cpu => (None, Engine::Cpu),
            Device::Auto | Device::Gpu => {
                // A driver that panics must not take the app with it.
                let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    gpu::Gpu::new(&weights)
                }))
                .unwrap_or_else(|_| Err("the GPU driver failed".to_owned()));
                match made {
                    Ok(gpu) => {
                        let engine = Engine::Gpu(gpu.name.clone());
                        (Some(gpu), engine)
                    }
                    Err(error) => (None, Engine::CpuAfterGpu(error)),
                }
            }
        };
        (
            Self::Model(Box::new(Model {
                weights,
                tokenizer,
                gpu,
            })),
            engine,
        )
    }

    fn id(&self) -> &'static str {
        match self {
            Self::Model(_) => MODEL,
            Self::Hashed => HASHED,
        }
    }

    fn embed(&mut self, text: &str, engine: &Mutex<Engine>) -> Vec<f32> {
        match self {
            Self::Hashed => hashed(text),
            Self::Model(model) => {
                let Model {
                    weights,
                    tokenizer,
                    gpu,
                } = &mut **model;
                let ids = tokenizer.encode(text, bert::MAX_TOKENS);
                if let Some(device) = gpu {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        device.forward(weights, &ids)
                    }))
                    .unwrap_or_else(|_| Err("the GPU driver failed".to_owned()));
                    match result {
                        Ok(vector) => return vector,
                        Err(error) => {
                            *gpu = None;
                            *lock(engine) = Engine::CpuAfterGpu(error);
                        }
                    }
                }
                weights.forward(&ids)
            }
        }
    }
}

/// The weights and vocabulary of the bundled model.
struct ModelFiles {
    weights: PathBuf,
    vocab: PathBuf,
}

/// Where the model is: `model.safetensors` and `vocab.txt` in
/// `SCRIPTSCHNELL_TERM_MODEL_DIR`, else in
/// `share/scriptschnell-term/models/all-MiniLM-L6-v2` beside the program's
/// `bin` directory (the AppImage), else beside the program as
/// `all-MiniLM-L6-v2.safetensors` and `all-MiniLM-L6-v2.vocab.txt`
/// (Windows, whose updater keeps files in one directory).
fn model_files() -> Option<ModelFiles> {
    let found = |weights: PathBuf, vocab: PathBuf| {
        (weights.is_file() && vocab.is_file()).then_some(ModelFiles { weights, vocab })
    };
    if let Some(dir) = std::env::var_os("SCRIPTSCHNELL_TERM_MODEL_DIR") {
        let dir = Path::new(&dir);
        return found(dir.join("model.safetensors"), dir.join("vocab.txt"));
    }
    let exe = std::env::current_exe().ok()?;
    let bin = exe.parent()?;
    let shared = bin.join("../share/scriptschnell-term/models").join(MODEL);
    found(shared.join("model.safetensors"), shared.join("vocab.txt")).or_else(|| {
        found(
            bin.join(format!("{MODEL}.safetensors")),
            bin.join(format!("{MODEL}.vocab.txt")),
        )
    })
}

/// The stand-in embedding: words and their letter trigrams hashed into
/// [`DIMS`] signed buckets. Commands that share words come out close.
fn hashed(text: &str) -> Vec<f32> {
    let mut v = vec![0.0f32; DIMS];
    let mut add = |bytes: &[u8], weight: f32| {
        // FNV-1a.
        let hash = (bytes.iter()).fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        });
        let sign = if hash >> 63 == 1 { -1.0 } else { 1.0 };
        v[(hash % DIMS as u64) as usize] += sign * weight;
    };
    let words = text
        .to_lowercase()
        .split(|c: char| c.is_whitespace() || "/=:,;'\"()[]{}".contains(c))
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    for word in &words {
        add(word.as_bytes(), 1.0);
        let padded = format!(" {word} ");
        for trigram in padded.as_bytes().windows(3) {
            add(trigram, 0.3);
        }
    }
    bert::normalize(&mut v);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cosine(a: &[f32], b: &[f32]) -> f32 {
        a.iter().zip(b).map(|(x, y)| x * y).sum()
    }

    #[test]
    fn hashed_embeddings_bring_similar_commands_close() {
        let test = hashed("cargo test -p cmdterm --lib");
        let close = hashed("cargo test -p cmdterm-env --lib");
        let far = hashed("npm run build");
        assert!(cosine(&test, &close) > 0.8, "{}", cosine(&test, &close));
        assert!(cosine(&test, &far) < 0.3, "{}", cosine(&test, &far));
    }

    #[test]
    fn runs_are_recorded_and_estimate_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let estimates = Estimates::shared(dir.path());
        assert_eq!(
            estimates.estimate("cargo build --release", "app", "sandbox"),
            None
        );
        estimates.record(Run {
            command: "cargo build --release".into(),
            project: "app".into(),
            kind: "sandbox".into(),
            ram: Some(3 << 30),
            cpu_secs: Some(120.0),
            secs: 20.0,
            killed: false,
        });
        let mut estimate = None;
        for _ in 0..200 {
            estimate = estimates.estimate("cargo build --release", "app", "sandbox");
            if estimate.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let estimate = estimate.expect("the run was recorded");
        assert_eq!(estimate.ram, Some(3 << 30));
        assert_eq!(estimate.cores, Some(6.0));
        assert!(dir.path().join("estimates.json").is_file());
        assert_eq!(estimates.count(), 1);
        // Off: no estimates and nothing recorded.
        estimates.configure(false, Device::Cpu);
        assert_eq!(
            estimates.estimate("cargo build --release", "app", "sandbox"),
            None
        );
        estimates.configure(true, Device::Cpu);
        estimates.clear().unwrap();
        assert_eq!(estimates.count(), 0);
        assert!(!dir.path().join("estimates.json").exists());
    }

    /// With `SCRIPTSCHNELL_TERM_MODEL_DIR` naming the model: it tells
    /// commands apart by meaning, and the GPU, where one is, agrees with the
    /// CPU.
    #[test]
    fn the_model_embeds_on_the_cpu_and_the_gpu_alike() {
        let Some(files) = model_files() else {
            eprintln!("skipped: no model; set SCRIPTSCHNELL_TERM_MODEL_DIR");
            return;
        };
        let vocab = std::fs::read_to_string(&files.vocab).unwrap();
        let tokenizer = tokenizer::Tokenizer::new(&vocab).unwrap();
        let weights = bert::Weights::load(&files.weights).unwrap();
        let embed = |text: &str| weights.forward(&tokenizer.encode(text, bert::MAX_TOKENS));
        // The similarities the sentence-transformers quickstart prints for
        // this model.
        let weather = embed("The weather is lovely today.");
        let sunny = embed("It's so sunny outside!");
        let stadium = embed("He drove to the stadium.");
        for (got, want) in [
            (cosine(&weather, &sunny), 0.6660),
            (cosine(&weather, &stadium), 0.1046),
            (cosine(&sunny, &stadium), 0.1411),
        ] {
            assert!((got - want).abs() < 0.002, "{got} is not {want}");
        }
        let test = embed("cargo test --workspace");
        let close = embed("cargo test -p cmdterm");
        let far = embed("docker compose up -d postgres");
        assert!(cosine(&test, &close) > cosine(&test, &far) + 0.1);
        let started = std::time::Instant::now();
        let long = "cargo clippy --workspace --all-targets --locked --target x86_64-pc-windows-gnu -- -D warnings";
        let cpu = embed(long);
        eprintln!("cpu: {:?}", started.elapsed());
        // A software adapter checks the shaders where no GPU is.
        match gpu::Gpu::open(&weights, true) {
            Ok(gpu) => {
                let ids = tokenizer.encode(long, bert::MAX_TOKENS);
                let _ = gpu.forward(&weights, &ids).unwrap();
                let started = std::time::Instant::now();
                let on_gpu = gpu.forward(&weights, &ids).unwrap();
                eprintln!("gpu {}: {:?}", gpu.name, started.elapsed());
                let diff = cpu
                    .iter()
                    .zip(&on_gpu)
                    .map(|(a, b)| (a - b).abs())
                    .fold(0.0, f32::max);
                assert!(diff < 1e-3, "GPU differs by {diff}");
            }
            Err(error) => eprintln!("no GPU check: {error}"),
        }
    }
}
