//! The table of past runs: per command, with its secrets removed, what it
//! used, and its embedding, which finds similar commands for new ones.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Commands the table keeps; the ones run longest ago go first.
pub const MAX_ENTRIES: usize = 2000;
/// How much a new run moves the running averages.
const ALPHA: f64 = 0.3;
/// Below this similarity a past command says nothing about a new one.
const SIMILAR: f32 = 0.8;
/// The most past commands one estimate draws on.
const NEIGHBORS: usize = 8;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    /// The command line with its secrets removed.
    pub command: String,
    /// The project's name, or empty outside one.
    #[serde(default)]
    pub project: String,
    /// Where it ran: `local`, `sandbox`, `container`, `ssh` and so on.
    #[serde(default)]
    pub kind: String,
    pub runs: u32,
    /// The running average of its peak memory, in bytes, where the app
    /// could watch its processes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram: Option<u64>,
    /// The highest peak seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram_max: Option<u64>,
    /// The running average of the cores it kept busy: CPU time over wall
    /// time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cores: Option<f64>,
    /// The running average of its wall time, in seconds.
    #[serde(default)]
    pub secs: f64,
    /// When it last ran, in seconds since the Unix epoch.
    #[serde(default)]
    pub last: u64,
    /// The embedding, little-endian f32 in base64; empty until computed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub vector: String,
}

/// One finished run.
#[derive(Clone, Debug, Default)]
pub struct Run {
    pub command: String,
    pub project: String,
    pub kind: String,
    pub ram: Option<u64>,
    pub cpu_secs: Option<f64>,
    pub secs: f64,
    /// Ended by a signal: only its memory counts, as a lower bound.
    pub killed: bool,
}

/// What a command will likely use.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Estimate {
    pub ram: Option<u64>,
    pub cores: Option<f64>,
    pub secs: Option<f64>,
    /// The runs it draws on.
    pub runs: u32,
    /// The similarity of the closest command, 1 for the same one.
    pub closest: f32,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Table {
    /// The model whose embeddings `vector` holds.
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub entries: Vec<Entry>,
    #[serde(skip)]
    vectors: Vec<Option<Vec<f32>>>,
}

impl Table {
    /// Reads the table at `path`; an empty one when there is none or it
    /// does not parse.
    pub fn load(path: &Path) -> Self {
        let mut table: Table = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        table.vectors = table.entries.iter().map(|e| decode(&e.vector)).collect();
        table
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(
            &tmp,
            serde_json::to_vec(self).map_err(std::io::Error::other)?,
        )?;
        std::fs::rename(tmp, path)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Drops the embeddings of another model, so they get computed again.
    pub fn use_model(&mut self, model: &str) {
        if self.model != model {
            self.model = model.to_owned();
            for entry in &mut self.entries {
                entry.vector.clear();
            }
            self.vectors.iter_mut().for_each(|v| *v = None);
        }
    }

    /// The commands that have no embedding yet, with their index.
    pub fn unembedded(&self) -> Vec<(usize, String)> {
        (self.vectors.iter().enumerate())
            .filter(|(_, v)| v.is_none())
            .map(|(i, _)| (i, self.entries[i].command.clone()))
            .collect()
    }

    /// Sets the embedding of entry `i` if it still holds `command`.
    pub fn set_vector(&mut self, i: usize, command: &str, vector: Vec<f32>) {
        if self.entries.get(i).is_some_and(|e| e.command == command) {
            self.entries[i].vector = encode(&vector);
            self.vectors[i] = Some(vector);
        }
    }

    /// Adds `run` to the entry of its command, or a new entry with
    /// `vector`.
    pub fn record(&mut self, run: &Run, vector: Option<Vec<f32>>, now: u64) {
        let found = self.entries.iter().position(|e| {
            e.command == run.command && e.project == run.project && e.kind == run.kind
        });
        let i = match found {
            Some(i) => i,
            None => {
                if self.entries.len() >= MAX_ENTRIES
                    && let Some(oldest) = (self.entries.iter().enumerate())
                        .min_by_key(|(_, e)| e.last)
                        .map(|(i, _)| i)
                {
                    self.entries.swap_remove(oldest);
                    self.vectors.swap_remove(oldest);
                }
                self.entries.push(Entry {
                    command: run.command.clone(),
                    project: run.project.clone(),
                    kind: run.kind.clone(),
                    ..Entry::default()
                });
                self.vectors.push(None);
                self.entries.len() - 1
            }
        };
        if let Some(vector) = vector
            && self.vectors[i].is_none()
        {
            self.entries[i].vector = encode(&vector);
            self.vectors[i] = Some(vector);
        }
        let entry = &mut self.entries[i];
        entry.last = now;
        if let Some(ram) = run.ram {
            entry.ram = Some(match entry.ram {
                Some(old) if entry.runs > 0 => average(old as f64, ram as f64) as u64,
                _ => ram,
            });
            entry.ram_max = Some(entry.ram_max.unwrap_or(0).max(ram));
        }
        if run.killed {
            return;
        }
        if let Some(cpu) = run.cpu_secs
            && run.secs > 0.0
        {
            let cores = cpu / run.secs;
            entry.cores = Some(match entry.cores {
                Some(old) if entry.runs > 0 => average(old, cores),
                _ => cores,
            });
        }
        entry.secs = match entry.runs {
            0 => run.secs,
            _ => average(entry.secs, run.secs),
        };
        entry.runs += 1;
    }

    /// What a command with embedding `query` will likely use, from the
    /// most similar commands; the same project and kind count a little
    /// closer. `None` without a similar command.
    pub fn estimate(&self, query: &[f32], project: &str, kind: &str) -> Option<Estimate> {
        let mut near: Vec<(f32, &Entry)> = (self.entries.iter().zip(&self.vectors))
            .filter(|(e, _)| e.runs > 0 || e.ram.is_some())
            .filter_map(|(e, v)| {
                let v = v.as_ref()?;
                let mut sim: f32 = v.iter().zip(query).map(|(a, b)| a * b).sum();
                if e.project == project {
                    sim += 0.03;
                }
                if e.kind == kind {
                    sim += 0.02;
                }
                (sim >= SIMILAR).then_some((sim.min(1.0), e))
            })
            .collect();
        if near.is_empty() {
            return None;
        }
        near.sort_by(|a, b| b.0.total_cmp(&a.0));
        near.truncate(NEIGHBORS);
        // The same command in the same place outweighs every neighbor.
        if near[0].0 >= 0.999 {
            near.truncate(1);
        }
        let weight = |sim: f32, e: &Entry| {
            let closeness = f64::from((sim - SIMILAR + 0.02) / (1.0 - SIMILAR + 0.02));
            closeness * closeness * f64::from(e.runs.clamp(1, 5))
        };
        let mean = |value: &dyn Fn(&Entry) -> Option<f64>| {
            let (sum, total) =
                near.iter()
                    .fold((0.0, 0.0), |(sum, total), (sim, e)| match value(e) {
                        Some(v) => (sum + v * weight(*sim, e), total + weight(*sim, e)),
                        None => (sum, total),
                    });
            (total > 0.0).then(|| sum / total)
        };
        // The average peak, but no less than most of the highest one, since
        // running short hurts more than waiting.
        let ram = mean(&|e| {
            let avg = e.ram? as f64;
            Some(avg.max(e.ram_max.unwrap_or(0) as f64 * 0.8))
        });
        Some(Estimate {
            ram: ram.map(|r| r as u64),
            cores: mean(&|e| e.cores),
            secs: mean(&|e| (e.runs > 0).then_some(e.secs)),
            runs: near.iter().map(|(_, e)| e.runs).sum(),
            closest: near[0].0,
        })
    }
}

fn average(old: f64, new: f64) -> f64 {
    old + ALPHA * (new - old)
}

fn encode(vector: &[f32]) -> String {
    let bytes: Vec<u8> = vector.iter().flat_map(|v| v.to_le_bytes()).collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn decode(text: &str) -> Option<Vec<f32>> {
    if text.is_empty() {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(text)
        .ok()?;
    Some(
        bytes
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(values: &[f32]) -> Vec<f32> {
        let mut v = values.to_vec();
        super::super::bert::normalize(&mut v);
        v
    }

    fn run(command: &str, ram: u64, cpu: f64, secs: f64) -> Run {
        Run {
            command: command.into(),
            project: "app".into(),
            kind: "sandbox".into(),
            ram: Some(ram),
            cpu_secs: Some(cpu),
            secs,
            killed: false,
        }
    }

    #[test]
    fn runs_of_a_command_average_and_similar_commands_estimate() {
        let mut table = Table::default();
        let build = unit(&[1.0, 0.0, 0.0]);
        table.record(
            &run("cargo build", 4 << 30, 80.0, 10.0),
            Some(build.clone()),
            1,
        );
        table.record(
            &run("cargo build", 2 << 30, 40.0, 10.0),
            Some(build.clone()),
            2,
        );
        let entry = &table.entries[0];
        assert_eq!(entry.runs, 2);
        assert_eq!(entry.ram_max, Some(4 << 30));
        // 4 GiB, then 30% of the way to 2 GiB.
        assert_eq!(
            entry.ram,
            Some(((4u64 << 30) as f64 * 0.7 + (2u64 << 30) as f64 * 0.3) as u64)
        );
        assert!((entry.cores.unwrap() - 6.8).abs() < 1e-9);
        // The same command: its own numbers, the peak no lower than 80% of
        // the highest.
        let same = table.estimate(&build, "app", "sandbox").unwrap();
        let want = entry.ram.unwrap().max((4u64 << 30) * 4 / 5);
        assert!(same.ram.unwrap().abs_diff(want) <= 1, "{same:?}");
        assert_eq!(same.runs, 2);
        // A close command borrows them; a different one gets nothing.
        let close = unit(&[0.95, 0.3, 0.0]);
        assert!(table.estimate(&close, "other", "local").is_some());
        assert_eq!(
            table.estimate(&unit(&[0.0, 1.0, 0.0]), "app", "sandbox"),
            None
        );
    }

    #[test]
    fn killed_runs_only_raise_the_memory_and_the_table_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("estimates.json");
        let mut table = Table::default();
        table.use_model("m1");
        let v = unit(&[0.0, 1.0]);
        table.record(&run("make", 1 << 20, 1.0, 1.0), Some(v.clone()), 5);
        let mut killed = run("make", 3 << 20, 50.0, 2.0);
        killed.killed = true;
        table.record(&killed, None, 6);
        assert_eq!(table.entries[0].runs, 1);
        assert_eq!(table.entries[0].ram_max, Some(3 << 20));
        assert_eq!(table.entries[0].secs, 1.0);
        table.save(&path).unwrap();
        let mut loaded = Table::load(&path);
        assert_eq!(loaded.entries, table.entries);
        assert!(loaded.unembedded().is_empty());
        // Another model's embeddings are computed again.
        loaded.use_model("m2");
        assert_eq!(loaded.unembedded(), vec![(0, "make".to_owned())]);
    }

    #[test]
    fn the_oldest_command_leaves_a_full_table() {
        let mut table = Table::default();
        for i in 0..MAX_ENTRIES as u64 {
            table.record(&run(&format!("job {i}"), 1, 1.0, 1.0), None, 10 + i);
        }
        table.record(&run("new", 1, 1.0, 1.0), None, 99_999);
        assert_eq!(table.len(), MAX_ENTRIES);
        assert!(!table.entries.iter().any(|e| e.command == "job 0"));
        assert!(table.entries.iter().any(|e| e.command == "new"));
    }
}
