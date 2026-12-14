//! A test component that writes a file and reads it back.
//!
//! The `virt-test` world has no export for writing files, so this component implements
//! `test-file-read` instead: it writes [`CONTENTS`] to `path`, then reads `path` back and returns
//! what it read. A test case expecting `CONTENTS` therefore passes only if both the write and the
//! read reach the same file. Any error is returned as a string starting with `ERR:`, which the
//! test harness reports as a mismatch.
use std::fs;

wit_bindgen::generate!({
    path: "../../../wit/p2",
    world: "virt-test",
    generate_all
});

/// The text this component writes.
const CONTENTS: &str = "The quick brown fox jumps over the lazy dog.\n";

struct VirtTestComponent;

impl Guest for VirtTestComponent {
    fn test_get_env() -> Vec<(String, String)> {
        unimplemented!();
    }
    fn test_get_config() -> Vec<(String, String)> {
        unimplemented!();
    }
    fn test_file_read(path: String) -> String {
        if let Err(err) = fs::write(&path, CONTENTS) {
            return format!("ERR: writing {path}\n{err:?}");
        }
        match fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(err) => format!("ERR: reading {path}\n{err:?}"),
        }
    }
    fn test_stdio() -> () {
        unimplemented!();
    }
}

export!(VirtTestComponent);
