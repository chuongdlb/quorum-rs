//! Port of `common/path.go` plus the Go `path/filepath` helpers it relies on (Unix semantics).

/// `runtime.GOOS` of the Go program this build replaces.
pub fn goos() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    }
}

/// Stands in for Go `runtime.Version()` in node names (a Go toolchain version such as
/// `go1.20.14` has no meaning here). Differs from Go by necessity; see the crate gaps.
pub const RUNTIME_VERSION: &str = "rust";

/// Go `common.MakeName`: `name/vversion/os/runtime`.
pub fn make_name(name: &str, version: &str) -> String {
    make_name_with(name, version, goos(), RUNTIME_VERSION)
}

/// `MakeName` with explicit `runtime.GOOS` and `runtime.Version()` values.
pub fn make_name_with(name: &str, version: &str, goos: &str, runtime_version: &str) -> String {
    format!("{name}/v{version}/{goos}/{runtime_version}")
}

/// Go `common.FileExist`: false only when `stat` reports "not exist"; any other error
/// (for instance permission denied) counts as existing.
pub fn file_exist(file_path: &str) -> bool {
    match std::fs::metadata(file_path) {
        Ok(_) => true,
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Go `filepath.IsAbs` (Unix).
pub fn is_abs(path: &str) -> bool {
    path.starts_with('/')
}

/// Go `filepath.Clean` (Unix): lexical shortest equivalent path.
pub fn clean(path: &str) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let rooted = path.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for comp in path.split('/') {
        match comp {
            "" | "." => {}
            ".." => {
                if let Some(&last) = out.last() {
                    if last != ".." {
                        out.pop();
                        continue;
                    }
                }
                if !rooted {
                    out.push("..");
                }
            }
            c => out.push(c),
        }
    }
    let body = out.join("/");
    match (rooted, body.is_empty()) {
        (true, _) => format!("/{body}"),
        (false, true) => ".".to_string(),
        (false, false) => body,
    }
}

/// Go `filepath.Join`: joins the non-empty elements with `/` and cleans the result
/// (empty string when every element is empty).
pub fn join(elems: &[&str]) -> String {
    let parts: Vec<&str> = elems.iter().copied().filter(|e| !e.is_empty()).collect();
    if parts.is_empty() {
        return String::new();
    }
    clean(&parts.join("/"))
}

/// Go `filepath.Split`: the directory (with trailing slash) and the final element.
pub fn split(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(i) => (&path[..=i], &path[i + 1..]),
        None => ("", path),
    }
}

/// Go `common.AbsolutePath`: `datadir/filename`, or `filename` itself if it is absolute.
pub fn absolute_path(datadir: &str, filename: &str) -> String {
    if is_abs(filename) {
        return filename.to_string();
    }
    join(&[datadir, filename])
}
