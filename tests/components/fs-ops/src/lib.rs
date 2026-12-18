//! A test component that operates on its filesystem, for the `fs-ops` test expectation.
use std::fs::{self, OpenOptions};
use std::io::{self, Write};

wit_bindgen::generate!({
    path: "../../../wit/p2",
    world: "virt-test",
    generate_all
});

struct VirtTestComponent;

impl Guest for VirtTestComponent {
    fn test_get_env() -> Vec<(String, String)> {
        unimplemented!();
    }
    fn test_get_config() -> Vec<(String, String)> {
        unimplemented!();
    }
    fn test_file_read(_path: String) -> String {
        unimplemented!();
    }
    fn test_fs_op(op: FsOp) -> Result<String, String> {
        apply(op).map_err(|err| format!("{:?}", err.kind()))
    }
    fn test_stdio() -> () {
        unimplemented!();
    }
    fn test_http_request(
        _method: String,
        _scheme: Option<String>,
        _authority: String,
        _path_with_query: String,
    ) -> bool {
        unimplemented!();
    }
}

fn apply(op: FsOp) -> io::Result<String> {
    match op {
        FsOp::ReadFile(path) => return fs::read_to_string(path),
        FsOp::WriteFile((path, contents)) => {
            let mut file = fs::File::create(path)?;
            file.write_all(contents.as_bytes())?;
            file.sync_all()?;
        }
        FsOp::AppendFile((path, contents)) => {
            let mut file = OpenOptions::new().append(true).create(true).open(path)?;
            file.write_all(contents.as_bytes())?;
        }
        FsOp::SetLen((path, len)) => OpenOptions::new().write(true).open(path)?.set_len(len)?,
        FsOp::CreateDir(path) => fs::create_dir(path)?,
        FsOp::RemoveDir(path) => fs::remove_dir(path)?,
        FsOp::RemoveFile(path) => fs::remove_file(path)?,
        FsOp::Rename((from, to)) => fs::rename(from, to)?,
    }
    Ok(String::new())
}

export!(VirtTestComponent);
