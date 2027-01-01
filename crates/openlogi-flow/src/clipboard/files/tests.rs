use super::*;

fn path(path: &str) -> RelativePath {
    path.to_owned().try_into().expect("a safe path")
}

fn file(name: &str, size: u64) -> Entry {
    Entry::File {
        path: path(name),
        size,
        modified: None,
    }
}

/// Each of these would leave the receiver's folder, or fail to be created, on
/// some OS.
#[test]
fn paths_that_leave_the_folder_or_cannot_be_created_are_refused() {
    for bad in [
        "",
        "/",
        "/etc/passwd",
        "..",
        "../up",
        "a/../../up",
        "a//b",
        "a/",
        "./a",
        r"a\b",
        r"C:\a",
        "C:",
        "a:stream",
        "CON",
        "a/nul.txt",
        "dot.",
        "space ",
        "a\0b",
        "a\nb",
    ] {
        assert!(RelativePath::try_from(bad.to_owned()).is_err(), "{bad:?}");
    }
    let good = path("folder/report \u{2013} 2026 (1).pdf");
    assert_eq!(
        good.below(Path::new("in")),
        ["in", "folder", "report \u{2013} 2026 (1).pdf"]
            .iter()
            .collect::<PathBuf>()
    );
}

#[test]
fn the_limits_cover_all_files_together() {
    let half = MAX_FILES_BYTES / 2;
    let full = FileList::new(vec![file("a", half), file("b", half)]).unwrap();
    assert_eq!(full.size_bytes(), MAX_FILES_BYTES);
    let over = vec![file("a", half), file("b", half + 1)];
    assert_eq!(FileList::new(over), Err(InvalidFileList::TooLarge));
    let overflow = vec![file("a", u64::MAX), file("b", 2)];
    assert_eq!(FileList::new(overflow), Err(InvalidFileList::TooLarge));
    assert_eq!(FileList::new(Vec::new()), Err(InvalidFileList::Empty));
    let many = vec![Entry::Folder(path("a")); MAX_ENTRIES + 1];
    assert_eq!(FileList::new(many), Err(InvalidFileList::TooMany));
}

#[test]
fn two_entries_never_share_a_path() {
    for (first, second) in [("a", "a"), ("Report", "report"), ("Ä", "ä")] {
        let list = vec![file(first, 1), Entry::Folder(path(second))];
        assert_eq!(FileList::new(list), Err(InvalidFileList::Duplicate));
    }
    FileList::new(vec![Entry::Folder(path("a")), file("a/a", 1)]).unwrap();
}

#[test]
fn a_list_keeps_folders_sizes_and_times() {
    let modified = SystemTime::UNIX_EPOCH + Duration::from_millis(1_790_000_000_123);
    let list = FileList::new(vec![
        Entry::Folder(path("empty")),
        Entry::File {
            path: path("empty/not"),
            size: 7,
            modified: Some(modified),
        },
        file("no time", 0),
    ])
    .unwrap();
    assert_eq!(FileList::decode(&list.encode().unwrap()), Ok(list));
}

#[test]
fn a_list_from_a_peer_is_checked_like_one_made_here() {
    let encoded = |relative_path: &str, size_bytes| {
        proto::FileList {
            files: vec![proto::FileEntry {
                relative_path: relative_path.to_owned(),
                size_bytes,
                ..Default::default()
            }],
            ..Default::default()
        }
        .try_encode_to_vec()
        .unwrap()
    };
    assert_eq!(FileList::decode(&encoded("a", 1)).unwrap().size_bytes(), 1);
    for (relative_path, size, expected) in [
        ("../a", 1, InvalidFileList::Name),
        ("../", 0, InvalidFileList::Name),
        ("a", MAX_FILES_BYTES + 1, InvalidFileList::TooLarge),
    ] {
        assert_eq!(
            FileList::decode(&encoded(relative_path, size)),
            Err(expected)
        );
    }
}

#[test]
fn debug_output_never_names_a_file() {
    let list = FileList::new(vec![file("secret.txt", 1)]).unwrap();
    let printed = format!("{list:?} {:?}", list.entries());
    assert!(!printed.contains("secret"), "{printed}");
}
