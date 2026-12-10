//! Port of the `testMatcher` of `tests/init_test.go`: skip patterns, directory walking and the
//! `go test` subtest naming scheme (so the ids line up with Go's).

use regex::Regex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Go's `testing` subtest name rewriting: spaces become underscores and non-printable runes
/// are escaped.
pub fn rewrite(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_whitespace() {
            out.push('_');
        } else if c.is_control() {
            let mut b = [0u8; 4];
            for byte in c.encode_utf8(&mut b).bytes() {
                out.push_str(&format!("\\x{byte:02x}"));
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[derive(Default)]
pub struct TestMatcher {
    skiploadpat: Vec<Regex>,
    slowpat: Vec<Regex>,
    failpat: Vec<(Regex, String)>,
    whitelistpat: Option<Regex>,
    /// `testing.Short()`
    pub short: bool,
}

impl TestMatcher {
    pub fn new() -> TestMatcher {
        TestMatcher::default()
    }

    /// slow marks tests that are skipped with `-short`.
    pub fn slow(&mut self, pattern: &str) {
        self.slowpat.push(Regex::new(pattern).unwrap());
    }

    /// skipLoad skips JSON loading of tests matching the pattern.
    pub fn skip_load(&mut self, pattern: &str) {
        self.skiploadpat.push(Regex::new(pattern).unwrap());
    }

    /// fails adds an expected failure for tests matching the pattern.
    pub fn fails(&mut self, pattern: &str, reason: &str) {
        assert!(!reason.is_empty(), "empty fail reason");
        self.failpat.push((Regex::new(pattern).unwrap(), reason.to_string()));
    }

    pub fn whitelist(&mut self, pattern: &str) {
        self.whitelistpat = Some(Regex::new(pattern).unwrap());
    }

    /// findSkip matches name against test skip patterns: (reason, skipload).
    pub fn find_skip(&self, name: &str) -> (String, bool) {
        for re in &self.slowpat {
            if re.is_match(name) && self.short {
                return ("skipped in -short mode".into(), false);
            }
        }
        for re in &self.skiploadpat {
            if re.is_match(name) {
                return ("skipped by skipLoad".into(), true);
            }
        }
        (String::new(), false)
    }

    /// Whether the whitelist (if any) lets the test file through.
    pub fn whitelisted(&self, name: &str) -> bool {
        match &self.whitelistpat {
            Some(p) => p.is_match(name),
            None => true,
        }
    }

    /// checkFailure checks whether a failure is expected: `Ok(())` for a pass or an expected
    /// failure, otherwise the error text.
    pub fn check_failure(&self, name: &str, err: Option<String>) -> Result<(), String> {
        let mut fail_reason = "";
        for (p, reason) in &self.failpat {
            if p.is_match(name) {
                fail_reason = reason;
                break;
            }
        }
        if !fail_reason.is_empty() {
            return match err {
                Some(_) => Ok(()),
                None => Err("test succeeded unexpectedly".into()),
            };
        }
        match err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// walk lists all the `.json` files below `dir` in `filepath.Walk` (lexical) order as
    /// `(name relative to dir, absolute path)`, honouring skipLoad directory patterns.
    pub fn walk(&self, dir: &Path) -> std::io::Result<Vec<(String, PathBuf)>> {
        let mut out = Vec::new();
        self.walk_inner(dir, dir, &mut out)?;
        Ok(out)
    }

    fn walk_inner(&self, root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> std::io::Result<()> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<_, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let path = e.path();
            let name = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            if e.file_type()?.is_dir() || (e.file_type()?.is_symlink() && path.is_dir()) {
                let (_, skipload) = self.find_skip(&format!("{name}/"));
                if skipload {
                    continue;
                }
                self.walk_inner(root, &path, out)?;
            } else if path.extension().map_or(false, |x| x == "json") {
                out.push((name, path));
            }
        }
        Ok(())
    }
}

/// Go's `testing` makes subtest names unique inside a parent by appending `#NN`.
#[derive(Default)]
pub struct UniqueNames {
    seen: HashMap<String, u32>,
}

impl UniqueNames {
    pub fn new() -> UniqueNames {
        UniqueNames::default()
    }

    /// `testing.(*matcher).unique`
    pub fn unique(&mut self, name: &str) -> String {
        let name = rewrite(name);
        match self.seen.get(&name).copied() {
            None => {
                self.seen.insert(name.clone(), 0);
                name
            }
            Some(mut n) => {
                loop {
                    let next = format!("{name}#{:02}", n + 1);
                    n += 1;
                    if !self.seen.contains_key(&next) {
                        self.seen.insert(name.clone(), n);
                        self.seen.insert(next.clone(), 0);
                        return next;
                    }
                }
            }
        }
    }
}
