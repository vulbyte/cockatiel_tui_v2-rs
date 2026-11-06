//! Runtime path resolution: where the engine, user database, modules and TUI
//! config live.
//!
//! The TUI used to bake every sibling path in at compile time via
//! `env!("CARGO_MANIFEST_DIR")`, which only works from a monorepo checkout. A
//! self-contained install (a single root holding `bin/`, `engine/`, `user-db/`,
//! `modules/` and `config/`) needs the same paths resolved at RUNTIME so the
//! binaries can be relocated as a unit.
//!
//! Precedence: an explicit `--install-root` / `COCKATIEL_HOME`, then a root
//! detected from the running executable (`<root>/bin/<exe>` next to
//! `<root>/engine`), then the legacy monorepo layout — which is byte-for-byte
//! the old behavior so development is unchanged.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Which on-disk arrangement the resolved [`Paths`] describes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Layout {
    /// A self-contained install root: `bin/`, `engine/`, `user-db/`,
    /// `modules/`, `config/`, `rank_chart.json`.
    Installed,
    /// The monorepo checkout the TUI has always run from.
    Legacy,
}

/// Every filesystem root the supervisor needs, resolved once at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// Kept as part of the descriptor for diagnostics/tests; the runtime reads
    /// the resolved fields below.
    #[allow(dead_code)]
    pub layout: Layout,
    /// For an installed layout, the install root; for legacy, the TUI crate
    /// dir (`CARGO_MANIFEST_DIR`). Kept for diagnostics/tests.
    #[allow(dead_code)]
    pub root: PathBuf,
    pub engine_dir: PathBuf,
    pub user_db_dir: PathBuf,
    pub tui_dir: PathBuf,
    pub modules_dir: PathBuf,
    pub rank_chart: PathBuf,
}

/// Resolve the layout from explicit inputs only — no environment reads, and no
/// filesystem access beyond the `engine/` existence probe rule 2 requires.
/// Pure so the precedence is pinned by unit tests instead of being observable
/// only by running an installed build.
pub fn resolve(install_root: Option<&Path>, exe: Option<&Path>, legacy_root: &Path) -> Paths {
    // 1. An explicit root always wins.
    if let Some(root) = install_root {
        return installed(root);
    }
    // 2. An exe under `<root>/bin` beside `<root>/engine` proves an install.
    if let Some(root) = exe.and_then(installed_root_from_exe) {
        return installed(&root);
    }
    // 3. Otherwise the monorepo checkout, exactly as before.
    legacy(legacy_root)
}

/// The installed layout: everything hangs off a single relocatable root.
fn installed(root: &Path) -> Paths {
    Paths {
        layout: Layout::Installed,
        root: root.to_path_buf(),
        engine_dir: root.join("engine"),
        user_db_dir: root.join("user-db"),
        tui_dir: root.join("config"),
        modules_dir: root.join("modules"),
        rank_chart: root.join("rank_chart.json"),
    }
}

/// The legacy monorepo layout. `root` is
/// `<repo>/modules/cockatiel_module-tui_v2-rs`: the repo root is two levels up,
/// `modules/` is its parent, and the user-database is now a nested submodule of
/// the engine (`<repo>/cockatiel_engine-rs/modules/cockatiel_user_database-rs`).
fn legacy(root: &Path) -> Paths {
    let modules_dir = root.join("..");
    let repo = modules_dir.join("..");
    let engine_dir = repo.join("cockatiel_engine-rs");
    Paths {
        layout: Layout::Legacy,
        root: root.to_path_buf(),
        user_db_dir: engine_dir.join("modules").join("cockatiel_user_database-rs"),
        engine_dir,
        tui_dir: root.to_path_buf(),
        modules_dir,
        rank_chart: repo.join("rank_chart.json"),
    }
}

/// Detect an install root from the running executable: an exe in `<root>/bin`
/// whose sibling `<root>/engine` exists is a self-contained install. The
/// `engine/` check is what distinguishes a real install from an unrelated
/// `bin/` directory that merely happens to contain the TUI.
fn installed_root_from_exe(exe: &Path) -> Option<PathBuf> {
    let parent = exe.parent()?;
    if parent.file_name() != Some(OsStr::new("bin")) {
        return None;
    }
    let root = parent.parent()?;
    if root.join("engine").exists() {
        Some(root.to_path_buf())
    } else {
        None
    }
}

static PATHS: OnceLock<Paths> = OnceLock::new();
static MODULES_OVERRIDE: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Resolve and cache the layout for this process. Called once from `main`
/// immediately after CLI parsing, BEFORE any path accessor. The explicit
/// `install_root` wins over `COCKATIEL_HOME`; both win over exe detection and
/// the legacy fallback. `modules_override` is the `--modules-dir` escape hatch.
pub fn init(install_root: Option<PathBuf>, modules_override: Option<PathBuf>) {
    let root = install_root.or_else(|| std::env::var_os("COCKATIEL_HOME").map(PathBuf::from));
    let exe = std::env::current_exe().ok();
    let _ = PATHS.set(resolve(
        root.as_deref(),
        exe.as_deref(),
        Path::new(env!("CARGO_MANIFEST_DIR")),
    ));
    let _ = MODULES_OVERRIDE.set(modules_override);
}

/// The resolved layout. Resolved lazily on first use when `init` was never
/// called, so tests and directly-started detached windows still work.
pub fn current() -> &'static Paths {
    PATHS.get_or_init(|| {
        let root = std::env::var_os("COCKATIEL_HOME").map(PathBuf::from);
        let exe = std::env::current_exe().ok();
        resolve(
            root.as_deref(),
            exe.as_deref(),
            Path::new(env!("CARGO_MANIFEST_DIR")),
        )
    })
}

/// The user-owned data root (`~/.cockatiel`, or `COCKATIEL_DATA_DIR`). Config,
/// rank charts and per-module runtime state live here so install directories
/// can be replaced without losing operator data.
pub fn user_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("COCKATIEL_DATA_DIR") {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".cockatiel")
}

/// Per-module runtime data root. A module update may replace the install
/// directory; this directory is never part of the release artifact.
pub fn module_data_dir(name: &str) -> PathBuf {
    user_data_dir().join("modules").join(name)
}

/// Resolve a module-owned file for READING: prefer the runtime data dir, and
/// only when that file does not exist fall back to the install directory. The
/// install copy is never written through this resolver, so an install can be
/// replaced without losing operator data. When neither exists the data-dir
/// path is returned (the place a new file belongs).
pub fn module_file(name: &str, install_dir: &Path, file: &str) -> PathBuf {
    resolve_module_file_for(&module_data_dir(name), install_dir, file)
}

/// The explicit-data-dir form of [`module_file`], used by the config editor and
/// by tests that must not touch the process-global data root.
pub fn resolve_module_file_for(data_dir: &Path, install_dir: &Path, file: &str) -> PathBuf {
    let data = data_dir.join(file);
    if data.exists() {
        return data;
    }
    let installed = install_dir.join(file);
    if installed.exists() {
        return installed;
    }
    data
}

/// Prepare a module's runtime data dir before launch: create it, then copy the
/// install directory's `.env` and top-level `*.json` files that are not already
/// present. The manifest (`cockatiel_module_info.json`) is install metadata, not
/// runtime state, so it is skipped; source trees and build output are never
/// copied. Existing data-dir files always win (never overwritten).
pub fn prepare_module_data_dir(name: &str, install_dir: &Path) -> std::io::Result<PathBuf> {
    let data_dir = module_data_dir(name);
    prepare_module_data_dir_in(&data_dir, install_dir)?;
    Ok(data_dir)
}

/// Make an interpreted module's source/assets reachable from its data-dir CWD
/// without copying them. Config-like files are already copied by
/// `prepare_module_data_dir`; everything else is linked back to the install
/// directory so `cargo run` / `python3 <root_file>` keeps working while writes
/// (clips, caches, bans, etc.) stay in the data dir. On platforms without
/// symlink support the caller keeps the install cwd.
pub fn link_module_runtime_files(data_dir: &Path, install_dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let Ok(entries) = std::fs::read_dir(install_dir) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if matches!(name_str.as_ref(), "cockatiel_module_info.json" | "target" | ".git")
                || name_str == ".env"
                || name_str.ends_with(".json")
            {
                continue;
            }
            let dst = data_dir.join(&name);
            if dst.exists() {
                continue;
            }
            let _ = symlink(entry.path(), &dst);
        }
    }
    let _ = install_dir;
    Ok(())
}

fn prepare_module_data_dir_in(data_dir: &Path, install_dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let Ok(entries) = std::fs::read_dir(install_dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let file_name = entry.file_name();
        let is_env = file_name == OsStr::new(".env");
        let is_top_level_json = path
            .extension()
            .map(|ext| ext == OsStr::new("json"))
            .unwrap_or(false);
        let is_manifest = file_name == OsStr::new(crate::plugins::MANIFEST_FILENAME);
        if !(is_env || (is_top_level_json && !is_manifest)) {
            continue;
        }
        let dest = data_dir.join(&file_name);
        if dest.exists() {
            if is_top_level_json {
                merge_missing_json(&dest, &path)?;
            }
        } else {
            std::fs::copy(&path, &dest)?;
        }
    }
    Ok(())
}

/// Merge keys from an install config into an existing data-dir config without
/// overwriting operator values. This is what carries `module_specific` (TTS
/// model/voice, Discord server list, term-chat filters) into data dirs that the
/// engine created with only connection fields.
fn merge_missing_json(dest: &Path, src: &Path) -> std::io::Result<()> {
    let Ok(dest_raw) = std::fs::read_to_string(dest) else {
        return Ok(());
    };
    let Ok(src_raw) = std::fs::read_to_string(src) else {
        return Ok(());
    };
    let Ok(mut dest_json) = serde_json::from_str::<serde_json::Value>(&dest_raw) else {
        return Ok(());
    };
    let Ok(src_json) = serde_json::from_str::<serde_json::Value>(&src_raw) else {
        return Ok(());
    };
    if merge_value_missing(&mut dest_json, &src_json) {
        if let Ok(pretty) = serde_json::to_string_pretty(&dest_json) {
            std::fs::write(dest, pretty)?;
        }
    }
    Ok(())
}

fn merge_value_missing(dst: &mut serde_json::Value, src: &serde_json::Value) -> bool {
    use serde_json::Value;
    match (dst, src) {
        (Value::Object(dst_map), Value::Object(src_map)) => {
            let mut changed = false;
            for (key, src_val) in src_map {
                match dst_map.get_mut(key) {
                    Some(dst_val) => changed |= merge_value_missing(dst_val, src_val),
                    None => {
                        dst_map.insert(key.clone(), src_val.clone());
                        changed = true;
                    }
                }
            }
            changed
        }
        (Value::Array(dst_arr), Value::Array(src_arr)) if dst_arr.is_empty() && !src_arr.is_empty() => {
            *dst_arr = src_arr.clone();
            true
        }
        _ => false,
    }
}

/// The modules directory: the `--modules-dir` override when set, else the
/// layout's default.
pub fn modules_dir() -> PathBuf {
    if let Some(Some(dir)) = MODULES_OVERRIDE.get() {
        return dir.clone();
    }
    current().modules_dir.clone()
}

/// Candidate locations for a service binary inside `dir`, in preference order:
/// the installed flat layout first, then the legacy cargo target dirs. The
/// `.exe` suffix is added on Windows. Pure, so callers (and tests) can build
/// the exact same list for error messages.
pub fn binary_candidates(dir: &Path, name: &str) -> Vec<PathBuf> {
    let name = if cfg!(target_os = "windows") {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    vec![
        dir.join(&name),
        dir.join("target").join("release").join(&name),
        dir.join("target").join("debug").join(&name),
    ]
}

fn binary_in(dir: &Path, name: &str) -> Option<PathBuf> {
    binary_candidates(dir, name).into_iter().find(|p| p.exists())
}

/// The engine executable: installed flat layout first, else the legacy target
/// dirs. `None` when nothing exists.
pub fn engine_binary() -> Option<PathBuf> {
    binary_in(&current().engine_dir, "cockatiel-engine-rs")
}

/// The user-database executable: installed flat layout first, else the legacy
/// target dirs. `None` when nothing exists.
pub fn user_db_binary() -> Option<PathBuf> {
    binary_in(&current().user_db_dir, "cockatiel-user-database")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{tag}-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn explicit_install_root_uses_the_installed_layout() {
        let root = Path::new("/opt/cockatiel");
        let p = resolve(Some(root), None, Path::new("/monorepo/modules/cockatiel_module-tui_v2-rs"));
        assert_eq!(p.layout, Layout::Installed);
        assert_eq!(p.root.as_path(), root);
        assert_eq!(p.engine_dir, root.join("engine"));
        assert_eq!(p.user_db_dir, root.join("user-db"));
        assert_eq!(p.tui_dir, root.join("config"));
        assert_eq!(p.modules_dir, root.join("modules"));
        assert_eq!(p.rank_chart, root.join("rank_chart.json"));
    }

    #[test]
    fn exe_under_bin_next_to_engine_detects_the_install_root() {
        let root = temp_root("ck-paths-exe");
        std::fs::create_dir_all(root.join("engine")).unwrap();
        let exe = root.join("bin").join("cockatiel-tui-v2");
        let p = resolve(None, Some(&exe), Path::new("/monorepo/modules/cockatiel_module-tui_v2-rs"));
        assert_eq!(p.layout, Layout::Installed);
        assert_eq!(p.root, root);
        assert_eq!(p.engine_dir, root.join("engine"));
        assert_eq!(p.tui_dir, root.join("config"));
        assert_eq!(p.modules_dir, root.join("modules"));
        assert_eq!(p.rank_chart, root.join("rank_chart.json"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn exe_under_bin_without_engine_dir_falls_back_to_legacy() {
        // A `bin/` parent alone is not proof of an install; the `engine/`
        // sibling is. Without it the monorepo layout must win.
        let root = temp_root("ck-paths-noeng");
        let exe = root.join("bin").join("cockatiel-tui-v2");
        let legacy = Path::new("/monorepo/modules/cockatiel_module-tui_v2-rs");
        let p = resolve(None, Some(&exe), legacy);
        assert_eq!(p.layout, Layout::Legacy);
        assert_eq!(p.engine_dir, legacy.join("..").join("..").join("cockatiel_engine-rs"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_layout_matches_the_compile_time_paths() {
        let legacy = Path::new("/monorepo/modules/cockatiel_module-tui_v2-rs");
        let p = resolve(None, None, legacy);
        assert_eq!(p.layout, Layout::Legacy);
        assert_eq!(p.engine_dir, legacy.join("..").join("..").join("cockatiel_engine-rs"));
        assert_eq!(
            p.user_db_dir,
            legacy.join("..").join("..").join("cockatiel_engine-rs").join("modules").join("cockatiel_user_database-rs")
        );
        assert_eq!(p.tui_dir, legacy);
        assert_eq!(p.modules_dir, legacy.join(".."));
        assert_eq!(p.rank_chart, legacy.join("..").join("..").join("rank_chart.json"));
    }

    #[test]
    fn engine_binary_prefers_installed_then_release_then_debug() {
        // Exercises the same resolver `engine_binary()` uses, with a temp
        // `<dir>/engine` so the ordering is pinned without touching the
        // process-global OnceLock.
        let root = temp_root("ck-paths-bin");
        let engine = root.join("engine");
        std::fs::create_dir_all(&engine).unwrap();
        let cands = binary_candidates(&engine, "cockatiel-engine-rs");
        assert_eq!(cands.len(), 3);
        let (flat, release, debug) = (cands[0].clone(), cands[1].clone(), cands[2].clone());

        // Nothing present -> None.
        assert_eq!(binary_in(&engine, "cockatiel-engine-rs"), None);

        // Legacy debug only.
        std::fs::create_dir_all(debug.parent().unwrap()).unwrap();
        std::fs::write(&debug, b"x").unwrap();
        assert_eq!(binary_in(&engine, "cockatiel-engine-rs"), Some(debug.clone()));

        // Legacy release beats debug.
        std::fs::create_dir_all(release.parent().unwrap()).unwrap();
        std::fs::write(&release, b"x").unwrap();
        assert_eq!(binary_in(&engine, "cockatiel-engine-rs"), Some(release.clone()));

        // The installed flat layout beats both.
        std::fs::write(&flat, b"x").unwrap();
        assert_eq!(binary_in(&engine, "cockatiel-engine-rs"), Some(flat));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prepare_module_data_dir_copies_runtime_files_and_skips_the_manifest() {
        let root = temp_root("ck-paths-prepare");
        let install = root.join("install");
        let data = root.join("data");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(install.join(".env"), "TOKEN=secret\n").unwrap();
        std::fs::write(install.join("config.json"), r#"{"port":1}"#).unwrap();
        std::fs::write(install.join("layout.json"), "{}").unwrap();
        std::fs::write(install.join(crate::plugins::MANIFEST_FILENAME), r#"{"name":"x"}"#).unwrap();
        std::fs::write(install.join("notes.txt"), "not runtime state").unwrap();
        std::fs::create_dir_all(install.join("src")).unwrap();
        std::fs::write(install.join("src/main.rs"), "source").unwrap();

        prepare_module_data_dir_in(&data, &install).unwrap();

        assert_eq!(std::fs::read_to_string(data.join(".env")).unwrap(), "TOKEN=secret\n");
        assert_eq!(std::fs::read_to_string(data.join("config.json")).unwrap(), r#"{"port":1}"#);
        assert_eq!(std::fs::read_to_string(data.join("layout.json")).unwrap(), "{}");
        assert!(!data.join(crate::plugins::MANIFEST_FILENAME).exists(), "manifest must not be copied");
        assert!(!data.join("notes.txt").exists(), "non-json files are not runtime state");
        assert!(!data.join("src").exists(), "source trees are never copied");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prepare_module_data_dir_merges_missing_module_specific_keys() {
        let root = std::env::temp_dir().join(format!("ckt-data-merge-{}", uuid::Uuid::now_v7()));
        let install = root.join("install");
        let data = root.join("data");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(
            install.join("config.json"),
            r#"{"ip":"127.0.0.1","module_specific":{"model":"voice-a","v":43,"servers":{"g":["c"]},"keep":"from-install"}}"#,
        )
        .unwrap();
        std::fs::write(
            data.join("config.json"),
            r#"{"ip":"127.0.0.1","module_specific":{"v":47,"keep":"operator"}}"#,
        )
        .unwrap();

        prepare_module_data_dir_in(&data, &install).unwrap();
        let merged: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(data.join("config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(merged["module_specific"]["model"], "voice-a");
        assert_eq!(merged["module_specific"]["v"], 47, "operator value wins");
        assert_eq!(merged["module_specific"]["servers"]["g"][0], "c");
        assert_eq!(merged["module_specific"]["keep"], "operator");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prepare_module_data_dir_never_overwrites_existing_values() {
        let root = temp_root("ck-paths-prepare-keep");
        let install = root.join("install");
        let data = root.join("data");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(install.join(".env"), "TOKEN=new\n").unwrap();
        std::fs::write(install.join("config.json"), r#"{"port":2}"#).unwrap();
        std::fs::write(data.join(".env"), "TOKEN=operator\n").unwrap();
        std::fs::write(data.join("config.json"), r#"{"port":9}"#).unwrap();

        prepare_module_data_dir_in(&data, &install).unwrap();

        assert_eq!(std::fs::read_to_string(data.join(".env")).unwrap(), "TOKEN=operator\n");
        assert_eq!(std::fs::read_to_string(data.join("config.json")).unwrap(), r#"{"port":9}"#);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn module_file_prefers_data_dir_and_falls_back_to_install_read_only() {
        let root = temp_root("ck-paths-resolve");
        let install = root.join("install");
        let data = root.join("data");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(install.join("config.json"), "{}").unwrap();

        // Absent from the data dir -> read the install copy.
        assert_eq!(
            resolve_module_file_for(&data, &install, "config.json"),
            install.join("config.json")
        );
        // Present in the data dir -> it always wins.
        std::fs::write(data.join("config.json"), "{}").unwrap();
        assert_eq!(
            resolve_module_file_for(&data, &install, "config.json"),
            data.join("config.json")
        );
        // Absent from both -> the data dir is the write target.
        assert_eq!(
            resolve_module_file_for(&data, &install, ".env"),
            data.join(".env")
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
