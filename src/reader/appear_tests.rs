//! A shared folder that didn't exist when the reader started is opened once
//! it does, without a restart.

use std::fs;

use super::*;
use crate::config::Root;

fn root(path: std::path::PathBuf) -> Root {
    Root {
        bots: Vec::new(),
        id: "solco".into(),
        label: "Solco".into(),
        path,
        follow_symlinks: false,
        writable: false,
        commands: false,
        network: false,
        local_services: true,
        reach: Vec::new(),
        read_budget: None,
    }
}

#[test]
fn a_folder_made_after_start_opens_once_it_exists() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let folder = base.join("bots/solco");
    let mut config = Config {
        roots: vec![root(folder.clone())],
        ..Config::default()
    };
    config.index.enabled = false;
    let paths = Paths::under(&base.join("cww"));
    let reader = Reader::new(&config, &paths, Changes::default()).unwrap();
    assert!(!reader.roots()[0].available);
    assert!(reader.appeared().is_empty(), "nothing to open yet");

    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("notes.txt"), "hello").unwrap();
    assert_eq!(reader.appeared(), vec![folder.clone()]);
    assert!(
        !reader.open_appeared(),
        "no new worker needed outside a sandbox"
    );

    assert!(reader.roots()[0].available);
    assert!(reader.appeared().is_empty());
    let listed = reader
        .list(&ListRequest {
            path: "solco:".into(),
            cursor: None,
        })
        .unwrap();
    assert!(listed.entries.iter().any(|e| e.name == "notes.txt"));
    assert!(reader.change_view().root("solco").is_ok());
}

#[test]
fn a_folder_that_exists_but_cant_be_opened_isnt_retried() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    // A file, not a folder: it exists, and opening it fails for good.
    let file = base.join("not-a-folder");
    fs::write(&file, "x").unwrap();
    let mut config = Config {
        roots: vec![root(file)],
        ..Config::default()
    };
    config.index.enabled = false;
    let reader = Reader::new(
        &config,
        &Paths::under(&base.join("cww")),
        Changes::default(),
    )
    .unwrap();
    assert!(!reader.roots()[0].available);
    assert!(reader.appeared().is_empty());
}

#[test]
fn a_file_where_the_folder_should_be_is_dropped_not_retried() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let path = base.join("later");
    let mut config = Config {
        roots: vec![root(path.clone())],
        ..Config::default()
    };
    config.index.enabled = false;
    let reader = Reader::new(
        &config,
        &Paths::under(&base.join("cww")),
        Changes::default(),
    )
    .unwrap();
    fs::write(&path, "x").unwrap();
    assert!(!reader.open_appeared(), "no new worker for a file");
    assert!(reader.appeared().is_empty());
    assert!(!reader.roots()[0].available);
}
