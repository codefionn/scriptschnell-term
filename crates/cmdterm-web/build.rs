//! Embeds the files `web/FILES.txt` lists, so the binary serves the web app
//! on its own.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;

use flate2::{Compression, write::GzEncoder};
use sha2::{Digest, Sha256};

fn main() {
    let web = Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
    let list = web.join("FILES.txt");
    println!("cargo:rerun-if-changed={}", list.display());
    let text = std::fs::read_to_string(&list).unwrap_or_default();
    let target = std::env::var("OUT_DIR").unwrap();
    let target = Path::new(&target);
    let mut out = String::from("&[\n");
    let mut encoded = String::from("&[\n");
    for path in text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let file = web.join(path);
        assert!(
            file.is_file(),
            "web/FILES.txt names {path}, which does not exist"
        );
        println!("cargo:rerun-if-changed={}", file.display());
        writeln!(
            out,
            "    ({path:?}, include_bytes!({:?})),",
            file.display().to_string()
        )
        .unwrap();
        // Do the work once at build time. Plain and gzip have the
        // same contents, so they share a weak validator.
        let bytes = std::fs::read(&file).unwrap();
        let hash = u128::from_be_bytes(Sha256::digest(&bytes)[..16].try_into().unwrap());
        let tag = format!(r#"W/"{hash:032x}""#);
        let compressed = target.join(format!("{hash:032x}.gz"));
        let mut gzip = GzEncoder::new(Vec::new(), Compression::best());
        gzip.write_all(&bytes).unwrap();
        std::fs::write(&compressed, gzip.finish().unwrap()).unwrap();
        writeln!(
            encoded,
            "    ({tag:?}, include_bytes!({:?})),",
            compressed.display().to_string()
        )
        .unwrap();
    }
    out.push(']');
    encoded.push(']');
    std::fs::write(target.join("assets.rs"), out).unwrap();
    std::fs::write(target.join("encoded.rs"), encoded).unwrap();
}
