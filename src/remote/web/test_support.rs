//! What the folder's tests share: a scaffolded folder in a temp dir, and
//! a way to drop a file into it.

use std::fs;

use super::WebDir;

pub(super) fn dir() -> (tempfile::TempDir, WebDir) {
    let temp = tempfile::tempdir().unwrap();
    let web = WebDir::new(temp.path());
    web.scaffold().unwrap();
    (temp, web)
}

pub(super) fn write(web: &WebDir, relative: &str, text: &str) {
    let path = web.root().join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}
