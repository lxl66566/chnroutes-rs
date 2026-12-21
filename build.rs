use std::{env, fs::File, io, path::Path};

use zstd::stream::write::Encoder;

/// Compression level of the bundled snapshot: fast builds for debug, smallest size for release.
fn compression_level() -> i32 {
    match env::var("PROFILE").as_deref() {
        Ok("release") => 22,
        _ => 1,
    }
}

fn main() {
    println!("cargo:rerun-if-changed=assets/apnic");
    println!("cargo:rerun-if-env-changed=PROFILE");
    let out_dir = env::var("OUT_DIR").unwrap();
    let dest_path = Path::new(&out_dir).join("apnic.zst");

    let mut input = File::open("assets/apnic").unwrap();
    let output = File::create(dest_path).unwrap();
    let mut encoder = Encoder::new(output, compression_level()).unwrap();
    io::copy(&mut input, &mut encoder).unwrap();
    encoder.finish().unwrap();
}
