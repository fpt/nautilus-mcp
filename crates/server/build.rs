//! Compiles the content packs in `contentpacks/` into the binary.
//!
//! Every directory there with a `pack.toml` becomes a built-in pack: its
//! files are listed in `$OUT_DIR/packs.rs` as `include_bytes!`, so adding a
//! template is adding a file — no list in the source to keep in step. A
//! pack's `cases/` (crops of real screens, for its tests) are compiled into
//! the tests only.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contentpacks");
    println!("cargo:rerun-if-changed={}", root.display());

    let mut packs: Vec<(String, PathBuf)> = std::fs::read_dir(&root)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.join("pack.toml").is_file())
                .map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), p))
                .collect()
        })
        .unwrap_or_default();
    packs.sort();

    let mut out = String::new();
    let mut tests = String::new();
    out.push_str("/// (path in the pack, bytes)\npub type File = (&'static str, &'static [u8]);\n");
    out.push_str(
        "/// (pack name, its files)\npub type Embedded = (&'static str, &'static [File]);\n\n",
    );
    out.push_str("pub static PACKS: &[Embedded] = &[\n");
    tests.push_str("#[cfg(test)]\npub static PACK_CASES: &[Embedded] = &[\n");
    for (name, dir) in &packs {
        let mut files = Vec::new();
        walk(dir, dir, &mut files);
        files.sort();
        let _ = writeln!(out, "    ({name:?}, &[");
        let _ = writeln!(tests, "    ({name:?}, &[");
        for (rel, abs) in files {
            let line = format!(
                "        ({rel:?}, include_bytes!({:?}) as &[u8]),\n",
                abs.canonicalize().unwrap().display().to_string()
            );
            if rel.starts_with("cases/") {
                tests.push_str(&line);
            } else if !rel.ends_with(".md") {
                out.push_str(&line);
            }
        }
        out.push_str("    ]),\n");
        tests.push_str("    ]),\n");
    }
    out.push_str("];\n");
    tests.push_str("];\n");
    out.push_str(&tests);

    let dest = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("packs.rs");
    std::fs::write(dest, out).unwrap();
}

fn walk(base: &Path, dir: &Path, files: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.filter_map(|e| e.ok()) {
        let p = e.path();
        let fname = e.file_name().to_string_lossy().into_owned();
        if fname.starts_with('.') {
            continue;
        }
        if p.is_dir() {
            walk(base, &p, files);
        } else {
            let rel = p
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            files.push((rel, p));
        }
    }
}
