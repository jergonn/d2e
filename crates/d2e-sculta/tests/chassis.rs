//! End-to-end check of the adapter against the real Sculta binary.
//!
//! The test is skipped (with a note on stderr) when neither `D2E_SCULTA_BIN`
//! nor `.tools/sculta/extracted/sculta.exe` is available, so a fresh checkout
//! without the downloaded binary still passes.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use d2e_sculta::{EvalOptions, PreviewView, Sculta, SCULTA_BIN_ENV};

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    let dir = env::temp_dir().join(format!("d2e-sculta-it-{label}-{}-{nanos}", process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn locate_binary() -> Option<PathBuf> {
    if let Some(value) = env::var_os(SCULTA_BIN_ENV) {
        let path = PathBuf::from(value);
        if path.is_file() {
            return Some(path);
        }
    }
    let bundled =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tools/sculta/extracted/sculta.exe");
    bundled.is_file().then_some(bundled)
}

#[test]
fn chassis_recipe_exports_watertight_glb_and_png_preview() {
    let Some(binary) = locate_binary() else {
        eprintln!(
            "skipping Sculta integration test: set {SCULTA_BIN_ENV} or place sculta.exe in .tools/sculta/extracted/"
        );
        return;
    };
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let recipe = repo_root.join("fixtures/sculta/chassis.sculta");
    assert!(recipe.is_file(), "missing recipe {}", recipe.display());

    let out_dir = unique_temp_dir("chassis");
    let sculta = Sculta::new(&binary).with_timeout(Duration::from_secs(20));
    let options = EvalOptions::new(&out_dir, "chassis").with_preview(PreviewView::Iso);
    let report = sculta
        .eval(&recipe, &options)
        .unwrap_or_else(|error| panic!("Sculta eval failed using {}: {error}", binary.display()));

    assert_eq!(report.glb_path, out_dir.join("chassis.glb"));
    assert!(
        report.warnings.is_empty(),
        "warnings: {:?}",
        report.warnings
    );
    assert!(
        report.summary.contains("chassis"),
        "summary: {}",
        report.summary
    );

    let part = report.part("chassis").expect("chassis part summary");
    assert_eq!(part.vertices, 184);
    assert_eq!(part.edges, 466);
    assert_eq!(part.faces, 280);
    assert_eq!(part.triangles, 372);
    assert_eq!(part.genus, Some(2), "two through holes give genus 2");
    assert_eq!(part.components, 1);
    assert!(part.watertight);
    assert!(part.consistent_winding);
    assert_eq!(part.non_manifold_edges, 0);
    assert_eq!(part.boundary_edges, 0);
    assert_eq!(part.size, Some([96.0, 58.0, 4.0]));
    let volume = part.volume.expect("volume");
    assert!(
        (volume - 21_794.514_986_908_41).abs() < 0.01,
        "unexpected volume {volume}"
    );

    let glb = fs::read(&report.glb_path).expect("read exported GLB");
    assert_eq!(glb.len() as u64, report.glb_bytes);
    assert_eq!(&glb[0..4], b"glTF");
    assert_eq!(u32::from_le_bytes(glb[4..8].try_into().unwrap()), 2);
    assert_eq!(
        u32::from_le_bytes(glb[8..12].try_into().unwrap()) as usize,
        glb.len()
    );

    let preview_path = report.preview_path.as_ref().expect("preview path");
    assert_eq!(preview_path, &out_dir.join("chassis.png"));
    let preview = fs::read(preview_path).expect("read preview PNG");
    assert_eq!(report.preview_bytes, Some(preview.len() as u64));
    assert!(
        preview.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
        "preview must carry the PNG signature"
    );

    let _ = fs::remove_dir_all(&out_dir);
}
