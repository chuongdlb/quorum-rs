// Builds the vendored Google LevelDB 1.22 (BSD licensed, see leveldb/LICENSE) together
// with the C ABI shim in leveldb/shim. LevelDB's on-disk format is the one goleveldb
// implements, which is what makes datadirs interchangeable with the Go binary.
use std::path::Path;

fn main() {
    let root = Path::new("leveldb");
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    for dir in ["db", "table", "util"] {
        for entry in std::fs::read_dir(root.join(dir)).unwrap() {
            let p = entry.unwrap().path();
            if p.extension().map_or(false, |e| e == "cc") {
                files.push(p);
            }
        }
    }
    files.push(root.join("shim/shim.cc"));
    files.sort();

    let mut b = cc::Build::new();
    b.cpp(true)
        .std("c++17")
        .opt_level(2)
        .debug(false)
        .warnings(false)
        .include(root)
        .include(root.join("include"))
        .include(root.join("shim"))
        .define("NDEBUG", "1")
        .define("LEVELDB_PLATFORM_POSIX", "1")
        .define("LEVELDB_HAS_PORT_CONFIG_H", "1")
        .define("LEVELDB_COMPILE_LIBRARY", None);
    for f in &files {
        b.file(f);
        println!("cargo:rerun-if-changed={}", f.display());
    }
    b.compile("quorum_leveldb");
    println!("cargo:rerun-if-changed=leveldb");
    println!("cargo:rerun-if-changed=build.rs");
}
