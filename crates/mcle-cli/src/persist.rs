//! `--state-dir`: load at start, save while running and at shutdown. Also the named snapshots
//! of `mcle state save|load|list`.

use crate::{client, daemon};
use anyhow::{anyhow, bail, Context, Result};
use clap::Args;
use mcle_core::ids::SeededIds;
use mcle_core::sandbox::Sandbox;
use mcle_core::store::MemoryStateStore;
use mcle_core::CoreOptions;
use mcle_gateway::{Gateway, SnapshotHooks};
use mcle_persist::{StateDir, TrackedStore};
use mcle_sdk::{Host, StateStore};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

/// IDs drawn after the last save of a killed process are unknown, so a restored sequence
/// resumes this far past the saved position.
const ID_MARGIN: u64 = 1 << 32;

#[derive(Args, Clone)]
pub struct PersistArgs {
    /// Keep state in this directory: load it at start, save it while running and at shutdown.
    #[arg(long, env = "MCLE_STATE_DIR")]
    state_dir: Option<PathBuf>,
    /// Pause between saves to --state-dir, which bounds what a killed process loses.
    #[arg(long, env = "MCLE_STATE_INTERVAL_MS", default_value = "5000",
          value_parser = clap::value_parser!(u64).range(10..))]
    state_interval_ms: u64,
    /// Run --state-import, --seed-file and --init-dir even when --state-dir restored state.
    #[arg(long, env = "MCLE_INIT_ON_RESTORE")]
    init_on_restore: bool,
}

impl PersistArgs {
    /// Nothing is read from or written to disk.
    pub fn none() -> Self {
        Self {
            state_dir: None,
            state_interval_ms: 5000,
            init_on_restore: false,
        }
    }
}

struct Disk {
    dir: StateDir,
    store: Arc<TrackedStore>,
}

pub struct Session {
    ids: Arc<SeededIds>,
    fixed_clock: bool,
    disk: Option<Disk>,
    loaded: Option<mcle_persist::Loaded>,
}

/// Builds the host. With `--state-dir` it takes the directory's lock and reads the snapshot,
/// and the store counts changes; without it the store is the plain one.
pub fn host(args: &PersistArgs, opts: &CoreOptions) -> Result<(Host, Session), String> {
    let ids = Arc::new(SeededIds::new(opts.seed));
    let (mut disk, mut loaded) = (None, None);
    let mut store: Arc<dyn StateStore> = Arc::new(MemoryStateStore::default());
    if let Some(path) = args
        .state_dir
        .as_deref()
        .filter(|p| !p.as_os_str().is_empty())
    {
        let fail = |e: &dyn std::fmt::Display| format!("--state-dir {}: {e}", path.display());
        let dir = StateDir::open(path).map_err(|e| fail(&e))?;
        loaded = dir.load().map_err(|e| fail(&e))?;
        let tracked = Arc::new(TrackedStore::default());
        store = tracked.clone();
        disk = Some(Disk {
            dir,
            store: tracked,
        });
    }
    let host = mcle_core::build_host_with(opts, store, ids.clone())?;
    let session = Session {
        ids,
        fixed_clock: opts.clock.starts_with("fixed:"),
        disk,
        loaded,
    };
    Ok((host, session))
}

struct Hooks {
    ids: Arc<SeededIds>,
    fixed_clock: bool,
}

impl SnapshotHooks for Hooks {
    fn export(&self, gw: &Gateway) -> Value {
        let mut host = json!({"ids": self.ids.position(), "sandboxes": gw.sandboxes().list()});
        if self.fixed_clock {
            if let Ok(now) = gw.host().clock.now().format(&Rfc3339) {
                host["clock"] = json!(now);
            }
        }
        host
    }

    fn restore(&self, gw: &Gateway, host: &Value) {
        let saved = host["ids"].as_u64().unwrap_or(0);
        self.ids.advance_to(saved.saturating_add(ID_MARGIN));
        let clock = &gw.host().clock;
        if let Some(then) = host["clock"]
            .as_str()
            .filter(|_| self.fixed_clock)
            .and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok())
        {
            let ahead = then - clock.now();
            if ahead.is_positive() {
                clock.advance(ahead);
            }
        }
        if let Ok(s) = serde_json::from_value::<Vec<Sandbox>>(host["sandboxes"].clone()) {
            gw.sandboxes().restore(s);
        }
    }
}

/// What makes a new save necessary. The ID position is left out: it moves on every request,
/// and `ID_MARGIN` covers it.
#[derive(PartialEq)]
struct Mark {
    changes: u64,
    sandboxes: Vec<Sandbox>,
    clock: Option<OffsetDateTime>,
}

struct Saver {
    gw: Arc<Gateway>,
    disk: Disk,
    hooks: Hooks,
    interval: Duration,
    saved: Mutex<Option<Mark>>,
}

impl Saver {
    fn mark(&self, changes: u64) -> Mark {
        Mark {
            changes,
            sandboxes: self.gw.sandboxes().list(),
            clock: self.hooks.fixed_clock.then(|| self.gw.host().clock.now()),
        }
    }

    /// Saves when something changed since the last successful save.
    fn save(&self) -> Result<()> {
        // Held across the write, so the last save cannot overlap a periodic one.
        let mut saved = self.saved.lock().unwrap_or_else(|p| p.into_inner());
        if saved.as_ref() == Some(&self.mark(self.disk.store.changes())) {
            return Ok(());
        }
        let start = std::time::Instant::now();
        let (frozen, changes) = self.disk.store.freeze();
        let frozen_in = start.elapsed();
        let mark = self.mark(changes);
        let data = frozen.to_json(&self.hooks.export(&self.gw))?;
        self.disk.dir.save(&data)?;
        tracing::debug!(
            bytes = data.len(),
            freeze_ms = frozen_in.as_secs_f64() * 1e3,
            total_ms = start.elapsed().as_secs_f64() * 1e3,
            "state saved"
        );
        *saved = Some(mark);
        Ok(())
    }
}

/// A restored instance whose saver has not started: nothing is written until startup seeding
/// is done, so a start that dies half way leaves no half-seeded state behind.
pub struct Ready {
    saver: Option<Arc<Saver>>,
    skip_init: bool,
}

impl Session {
    pub fn attach(self, args: &PersistArgs, gw: &Arc<Gateway>) -> Result<Ready, String> {
        let hooks = Hooks {
            ids: self.ids,
            fixed_clock: self.fixed_clock,
        };
        gw.set_snapshot_hooks(Arc::new(Hooks {
            ids: hooks.ids.clone(),
            fixed_clock: hooks.fixed_clock,
        }));
        let (mut restored, mut recovered) = (false, false);
        if let Some(l) = self.loaded {
            if let Some(why) = &l.recovered {
                eprintln!(
                    "mcle: WARNING: {why}; restored the previous save, later changes are lost"
                );
                recovered = true;
            }
            let n = gw.import_snapshot(l.doc).map_err(|e| e.to_string())?;
            restored = n > 0;
        }
        let saver = self.disk.map(|disk| {
            let s = Saver {
                gw: gw.clone(),
                disk,
                hooks,
                interval: Duration::from_millis(args.state_interval_ms),
                saved: Mutex::new(None),
            };
            if !recovered {
                let now = s.mark(s.disk.store.changes());
                *s.saved.lock().unwrap_or_else(|p| p.into_inner()) = Some(now);
            }
            Arc::new(s)
        });
        Ok(Ready {
            saver,
            skip_init: restored && !args.init_on_restore,
        })
    }
}

static RUNNING: OnceLock<(Arc<Saver>, tokio::task::JoinHandle<()>)> = OnceLock::new();

async fn save_off_thread(saver: Arc<Saver>) {
    let done = tokio::task::spawn_blocking(move || saver.save()).await;
    if let Err(e) = done.map_err(anyhow::Error::from).and_then(|r| r) {
        eprintln!("mcle: saving state: {e:#}");
    }
}

impl Ready {
    /// Whether restored state takes the place of the startup snapshot and seeds.
    pub fn skip_init(&self) -> bool {
        self.skip_init
    }

    pub fn start(self) {
        let Some(saver) = self.saver else { return };
        let s = saver.clone();
        let task = tokio::spawn(async move {
            loop {
                save_off_thread(s.clone()).await;
                tokio::time::sleep(s.interval).await;
            }
        });
        let _ = RUNNING.set((saver, task));
    }
}

/// The last save, once the listener has stopped. Does nothing without `--state-dir`.
pub async fn flush() {
    if let Some((saver, task)) = RUNNING.get() {
        task.abort();
        save_off_thread(saver.clone()).await;
    }
}

fn snapshot_dir() -> Result<PathBuf> {
    Ok(daemon::data_dir()?.join("snapshots"))
}

fn snapshot_path(name: &str) -> Result<PathBuf> {
    daemon::check_name("snapshot", name)?;
    Ok(snapshot_dir()?.join(format!("{name}.json")))
}

async fn body_of(r: Result<(u16, String)>) -> Result<String> {
    let (status, body) = r?;
    if !(200..300).contains(&status) {
        bail!("HTTP {status}: {}", body.trim());
    }
    Ok(body)
}

pub fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    mcle_persist::write_private(path, data).with_context(|| format!("writing {}", path.display()))
}

pub async fn save_named(name: &str, target: &daemon::TargetArgs) -> Result<()> {
    let path = snapshot_path(name)?;
    let url = daemon::target(target)?.url;
    let body = body_of(client::get(&format!("{url}/_mcle/state/export")).await).await?;
    write_private(&path, body.as_bytes())?;
    println!("mcle: saved `{name}` ({})", path.display());
    Ok(())
}

pub async fn load_named(name: &str, target: &daemon::TargetArgs) -> Result<()> {
    let path = snapshot_path(name)?;
    let data = std::fs::read(&path).map_err(|e| anyhow!("no snapshot `{name}`: {e}"))?;
    let url = daemon::target(target)?.url;
    body_of(client::post(&format!("{url}/_mcle/state/import"), data).await).await?;
    println!("mcle: loaded `{name}`");
    Ok(())
}

pub fn list_named() -> Result<()> {
    let entries = match std::fs::read_dir(snapshot_dir()?) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let mut found: Vec<(String, u64)> = entries
        .filter_map(|e| {
            let e = e.ok()?;
            let file = e.file_name().into_string().ok()?;
            let name = file.strip_suffix(".json")?.to_string();
            daemon::check_name("snapshot", &name).ok()?;
            Some((name, e.metadata().ok()?.len()))
        })
        .collect();
    found.sort();
    for (name, bytes) in found {
        println!("{name}\t{bytes} bytes");
    }
    Ok(())
}
