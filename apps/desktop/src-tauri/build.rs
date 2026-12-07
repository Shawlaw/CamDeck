//! Build script for the CamDeck Fork desktop shell.
//!
//! Two jobs:
//!  1. run `tauri-build` so Tauri bundles the frontend and generates the context;
//!  2. derive the *about* build pins (upstream evaluated SHA, engine base commit, engine
//!     patch SHA-256, feature-matrix counts) from the repository's pin files at compile
//!     time, so `about_info` never ships a hardcoded or stale SHA.
//!
//! No application ACL manifest is generated: the loopback-served page never calls Tauri
//! IPC (see `docs/ui/design.md` §Renderer→core channel), so there are no app commands to
//! grant and the capability set can stay empty.
//!
//! The pin values are emitted as `cargo:rustc-env` variables and consumed with `env!` in
//! `src/buildinfo.rs`. If a pin file is missing or malformed the build fails instead of
//! silently presenting an empty SHA.

use sha2::{Digest, Sha256};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    tauri_build::try_build(tauri_build::Attributes::default()).expect("tauri-build failed");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir
        .ancestors()
        .nth(3)
        .expect("apps/desktop/src-tauri must be three levels below the repository root")
        .to_path_buf();

    println!(
        "cargo:rerun-if-changed={}",
        repo_root.join("tools.lock.toml").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        repo_root.join("engine_patch/BASE_COMMIT").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        repo_root.join("engine_patch/go2rtc_camdeck.patch").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        repo_root.join("docs/upstream/feature-matrix.tsv").display()
    );

    let lock = read_required(&repo_root.join("tools.lock.toml"));
    let lock_values = parse_toml_assignments(&lock);

    let value = |key: &str| -> String {
        lock_values.get(key).cloned().unwrap_or_else(|| {
            panic!("tools.lock.toml is missing the pin `{key}` required by about_info")
        })
    };

    let upstream_repository = value("camdeck_repository");
    let upstream_tag = value("camdeck_baseline_tag");
    let upstream_commit = value("camdeck_baseline_commit");
    let engine_repository = value("engine_repository");
    let engine_base_commit = value("engine_base_commit");
    let engine_license = value("engine_license");
    let recorded_at = value("recorded_at");

    // The patch hash is recomputed from the bytes on disk and compared with the pin in
    // tools.lock.toml; a mismatch is reported to the UI instead of being hidden.
    let patch_bytes = fs::read(repo_root.join("engine_patch/go2rtc_camdeck.patch"))
        .expect("engine_patch/go2rtc_camdeck.patch must exist");
    let patch_sha256 = hex_sha256(&patch_bytes);
    let lock_patch_sha256 = match lock_values
        .get("\"engine_patch/go2rtc_camdeck.patch\"")
        .cloned()
    {
        Some(value) => value,
        None => panic!("tools.lock.toml has no hash for engine_patch/go2rtc_camdeck.patch"),
    };

    let base_commit_file = read_required(&repo_root.join("engine_patch/BASE_COMMIT"))
        .trim()
        .to_string();

    let matrix = read_required(&repo_root.join("docs/upstream/feature-matrix.tsv"));
    let counts = count_feature_matrix(&matrix);

    emit("CAMDECK_UPSTREAM_REPOSITORY", &upstream_repository);
    emit("CAMDECK_UPSTREAM_TAG", &upstream_tag);
    emit("CAMDECK_UPSTREAM_COMMIT", &upstream_commit);
    emit("CAMDECK_ENGINE_REPOSITORY", &engine_repository);
    emit("CAMDECK_ENGINE_BASE_COMMIT", &engine_base_commit);
    emit("CAMDECK_ENGINE_BASE_COMMIT_FILE", &base_commit_file);
    emit("CAMDECK_ENGINE_LICENSE", &engine_license);
    emit("CAMDECK_ENGINE_PATCH_PATH", "engine_patch/go2rtc_camdeck.patch");
    emit("CAMDECK_ENGINE_PATCH_SHA256", &patch_sha256);
    emit("CAMDECK_ENGINE_PATCH_LOCK_SHA256", &lock_patch_sha256);
    emit("CAMDECK_PINS_RECORDED_AT", &recorded_at);
    emit("CAMDECK_FEATURE_TOTAL", &counts.total.to_string());
    emit("CAMDECK_FEATURE_IMPLEMENTED", &counts.implemented.to_string());
    emit("CAMDECK_FEATURE_ABSENT", &counts.absent.to_string());
    emit("CAMDECK_FEATURE_DEFERRED", &counts.deferred.to_string());
    emit("CAMDECK_FEATURE_REQUIRED", &counts.required.to_string());
    emit(
        "CAMDECK_FEATURE_NOT_APPLICABLE",
        &counts.not_applicable.to_string(),
    );
}

fn emit(key: &str, value: &str) {
    // rustc-env values are trusted build inputs from the repository pins, never from the
    // WebView; newlines would corrupt the directive, so reject them defensively.
    assert!(!value.contains('\n'), "build pin {key} contains a newline");
    println!("cargo:rustc-env={key}={value}");
}

fn read_required(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|err| panic!("required build pin file {} unreadable: {err}", path.display()))
}

fn hex_sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Minimal `key = "value"` reader for `tools.lock.toml`.
///
/// The file is flat apart from table headers; only the specific pin keys are needed, so
/// pulling in a TOML parser as a build dependency would be unnecessary weight. Values
/// keep their quotes stripped and an inline `#` comment is ignored because the parser
/// stops at the closing quote.
fn parse_toml_assignments(text: &str) -> std::collections::BTreeMap<String, String> {
    let mut values = std::collections::BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        let Some((key, rest)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let rest = rest.trim();
        if !rest.starts_with('"') {
            continue;
        }
        let mut out = String::new();
        let mut escaped = false;
        let mut closed = false;
        for ch in rest[1..].chars() {
            if escaped {
                out.push(ch);
                escaped = false;
                continue;
            }
            match ch {
                '\\' => escaped = true,
                '"' => {
                    closed = true;
                    break;
                }
                other => out.push(other),
            }
        }
        if closed {
            values.insert(key.to_string(), out);
        }
    }
    values
}

#[derive(Debug, Default, PartialEq, Eq)]
struct FeatureCounts {
    total: usize,
    implemented: usize,
    absent: usize,
    deferred: usize,
    required: usize,
    not_applicable: usize,
}

/// Counts the upstream feature matrix rows by `upstream_state` and `port_target`.
///
/// The matrix is the fork's upstream-coverage source of truth (docs/upstream); the About
/// page shows these counts instead of a hand-written parity claim. `upstream_state` mixes
/// plain states with qualified notes (`implemented (engine-side Go)`,
/// `source-only, unpublished`, `not implemented`); implemented* counts as shipped by the
/// upstream desktop product, everything else as not shipped.
fn count_feature_matrix(tsv: &str) -> FeatureCounts {
    let mut counts = FeatureCounts::default();
    let mut lines = tsv.lines();
    let header = lines.next().unwrap_or_default();
    let columns: Vec<&str> = header.split('\t').collect();
    let index = |name: &str| -> usize {
        columns
            .iter()
            .position(|col| *col == name)
            .unwrap_or_else(|| panic!("feature-matrix.tsv is missing the `{name}` column"))
    };
    let upstream_state = index("upstream_state");
    let port_target = index("port_target");
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let cells: Vec<&str> = line.split('\t').collect();
        if cells.len() <= upstream_state.max(port_target) {
            panic!("feature-matrix.tsv row is truncated: {line}");
        }
        counts.total += 1;
        if cells[upstream_state].starts_with("implemented") {
            counts.implemented += 1;
        } else {
            counts.absent += 1;
        }
        match cells[port_target] {
            "required" => counts.required += 1,
            "deferred" => counts.deferred += 1,
            "not-applicable" => counts.not_applicable += 1,
            other => panic!("unexpected port_target `{other}` in feature-matrix.tsv"),
        }
    }
    counts
}
