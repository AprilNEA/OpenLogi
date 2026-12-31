use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};

use super::{
    FIRST_RELEASE_RULES, GrantError, RULES, RULES_FILE, STAGING_FILE, grant_outcome,
    is_install_request,
};

/// The root half must never write through a link into some other file. A
/// staging file left by a killed run does not block the next one.
#[test]
fn writing_replaces_a_symlink_instead_of_following_it() {
    let dir = tempfile::tempdir().expect("scratch dir");
    let victim = dir.path().join("victim");
    fs::write(&victim, "untouched").expect("victim file");
    let destination = dir.path().join(RULES_FILE);
    symlink(&victim, &destination).expect("planted symlink");
    fs::write(dir.path().join(STAGING_FILE), "half-written").expect("stale staging file");

    super::write_rules(dir.path()).expect("rules written");

    assert_eq!(fs::read_to_string(&victim).expect("victim"), "untouched");
    let metadata = fs::symlink_metadata(&destination).expect("destination");
    assert!(metadata.is_file(), "the destination is a regular file now");
    assert_eq!(metadata.permissions().mode() & 0o777, 0o644);
    assert_eq!(fs::read_to_string(&destination).expect("rules"), RULES);
    assert!(
        !dir.path().join(STAGING_FILE).exists(),
        "staging file renamed away"
    );
}

/// An identical file is what every package installs.
#[test]
fn writing_leaves_an_identical_file_in_place() {
    let dir = tempfile::tempdir().expect("scratch dir");
    let destination = dir.path().join(RULES_FILE);
    fs::write(&destination, RULES).expect("packaged rules");
    let packaged = fs::metadata(&destination).expect("packaged").ino();

    super::write_rules(dir.path()).expect("nothing to write");
    assert_eq!(fs::metadata(&destination).expect("rules").ino(), packaged);

    fs::write(&destination, "# edited\n").expect("edited rules");
    super::write_rules(dir.path()).expect("rules rewritten");
    assert_eq!(fs::read_to_string(&destination).expect("rules"), RULES);
}

/// When the package already ships the same rules under `/usr/lib`, placing
/// removes an unmodified OpenLogi copy from `/etc`: udev would let that copy
/// shadow the package's rules after every later upgrade. The packaged file is
/// never changed.
#[test]
fn placing_removes_an_unmodified_admin_copy_when_the_package_ships_the_rules() {
    let packaged = tempfile::tempdir().expect("packaged dir");
    let admin = tempfile::tempdir().expect("admin dir");
    let admin_rules = admin.path().join(RULES_FILE);
    let packaged_rules = packaged.path().join(RULES_FILE);
    fs::write(&packaged_rules, RULES).expect("packaged rules");

    for copy in [
        RULES.to_owned(),
        format!("# Annotated by hand.\n{RULES}"),
        first_release_file(),
    ] {
        fs::write(&admin_rules, &copy).expect("admin copy");
        super::place_rules(packaged.path(), admin.path()).expect("admin copy removed");
        assert!(!admin_rules.exists(), "no shadowing copy for {copy:?}");
        assert_eq!(
            fs::read_to_string(&packaged_rules).expect("packaged"),
            RULES
        );
    }
}

/// A missing or different packaged file gets the `/etc` copy, and an identical
/// one there is then kept.
#[test]
fn placing_writes_the_admin_copy_when_the_package_ships_other_rules() {
    let packaged = tempfile::tempdir().expect("packaged dir");
    let admin = tempfile::tempdir().expect("admin dir");
    let admin_rules = admin.path().join(RULES_FILE);

    fs::write(packaged.path().join(RULES_FILE), "# older\n").expect("older rules");
    super::place_rules(packaged.path(), admin.path()).expect("admin copy written");
    assert_eq!(fs::read_to_string(&admin_rules).expect("rules"), RULES);
    super::place_rules(packaged.path(), admin.path()).expect("identical admin copy kept");
    assert_eq!(fs::read_to_string(&admin_rules).expect("rules"), RULES);
}

/// An administrator's differing `/etc` copy is never overwritten: placing
/// refuses with `Overridden` and leaves its bytes alone, whether or not the
/// package ships the same rules. A symlink to `/dev/null` masks the rule the
/// same way and stays a symlink.
#[test]
fn placing_refuses_to_overwrite_a_differing_admin_copy() {
    let packaged = tempfile::tempdir().expect("packaged dir");
    let admin = tempfile::tempdir().expect("admin dir");
    let admin_rules = admin.path().join(RULES_FILE);
    let is_overridden = |result: Result<(), super::InstallError>| {
        matches!(result, Err(super::InstallError::Overridden { .. }))
    };

    fs::write(&admin_rules, "# admin\n").expect("admin rules");
    fs::write(packaged.path().join(RULES_FILE), RULES).expect("packaged rules");
    assert!(is_overridden(super::place_rules(
        packaged.path(),
        admin.path()
    )));
    assert_eq!(
        fs::read_to_string(&admin_rules).expect("admin"),
        "# admin\n"
    );

    fs::remove_file(packaged.path().join(RULES_FILE)).expect("no packaged rules");
    assert!(is_overridden(super::place_rules(
        packaged.path(),
        admin.path()
    )));
    assert_eq!(
        fs::read_to_string(&admin_rules).expect("admin"),
        "# admin\n"
    );

    fs::remove_file(&admin_rules).expect("admin rules removed");
    symlink("/dev/null", &admin_rules).expect("masking symlink");
    fs::write(packaged.path().join(RULES_FILE), RULES).expect("packaged rules");
    assert!(is_overridden(super::place_rules(
        packaged.path(),
        admin.path()
    )));
    let metadata = fs::symlink_metadata(&admin_rules).expect("admin link");
    assert!(
        metadata.file_type().is_symlink(),
        "the mask is left in place"
    );
}

/// Only the rule lines decide: the same rules under other comments grant the
/// same access, so the copy is left byte for byte alone.
#[test]
fn placing_leaves_a_copy_with_the_same_rules_and_other_comments_alone() {
    let packaged = tempfile::tempdir().expect("packaged dir");
    let admin = tempfile::tempdir().expect("admin dir");
    let admin_rules = admin.path().join(RULES_FILE);
    let copy = format!("# Annotated by hand.\n{RULES}");
    fs::write(&admin_rules, &copy).expect("admin copy");

    super::place_rules(packaged.path(), admin.path()).expect("same rules accepted");
    assert_eq!(fs::read_to_string(&admin_rules).expect("admin copy"), copy);
}

/// Without a packaged copy, the first release's file is ours, so it is replaced
/// with the current rules. (With one, it is removed; see the test above.)
#[test]
fn placing_replaces_the_first_release_copy() {
    let packaged = tempfile::tempdir().expect("packaged dir");
    let admin = tempfile::tempdir().expect("admin dir");
    let admin_rules = admin.path().join(RULES_FILE);
    fs::write(&admin_rules, first_release_file()).expect("first release copy");

    super::place_rules(packaged.path(), admin.path()).expect("first release replaced");
    assert_eq!(fs::read_to_string(&admin_rules).expect("rules"), RULES);
}

/// The first release's file as it was installed, with its header comments.
fn first_release_file() -> String {
    format!("# OpenLogi udev rules\n#\n# Grants access to Logitech devices.\n{FIRST_RELEASE_RULES}")
}

/// A first-release copy that lost one of its rules was edited by someone:
/// refused, and left alone.
#[test]
fn placing_refuses_a_customised_first_release_copy() {
    let packaged = tempfile::tempdir().expect("packaged dir");
    let admin = tempfile::tempdir().expect("admin dir");
    let admin_rules = admin.path().join(RULES_FILE);
    let customised = format!(
        "# OpenLogi udev rules\n{}\n",
        FIRST_RELEASE_RULES
            .lines()
            .skip(1)
            .collect::<Vec<_>>()
            .join("\n")
    );
    fs::write(&admin_rules, &customised).expect("customised copy");

    assert!(matches!(
        super::place_rules(packaged.path(), admin.path()),
        Err(super::InstallError::Overridden { .. })
    ));
    assert_eq!(
        fs::read_to_string(&admin_rules).expect("admin copy"),
        customised
    );
}

#[test]
fn pkexec_exit_status_maps_to_the_grant_outcome() {
    let failed = |reason: &str| Err(GrantError::Failed(reason.to_owned()));
    let cases = [
        (Some(0), "", Ok(())),
        (
            Some(126),
            "Error executing command as another user: Request dismissed\n",
            Err(GrantError::Cancelled),
        ),
        (
            Some(127),
            "Error executing command as another user: Not authorized\n\nThis incident has been reported.\n",
            failed("Not authorized"),
        ),
        (
            Some(1),
            "Error: `udevadm control --reload-rules` failed: Failed to send reload request\n",
            failed("`udevadm control --reload-rules` failed: Failed to send reload request"),
        ),
        (Some(1), "", failed("pkexec exited with status 1")),
        (None, "", failed("pkexec was terminated by a signal")),
    ];
    for (code, stderr, expected) in cases {
        assert_eq!(
            grant_outcome(code, stderr.as_bytes()),
            expected,
            "{code:?} {stderr:?}"
        );
    }
}

#[test]
fn only_the_bare_install_argument_is_an_install_request() {
    let cases: [(&[&str], bool); 5] = [
        (&["openlogi-desktop", "--install-udev-rules"], true),
        (&["openlogi-desktop"], false),
        (&["openlogi-desktop", "openlogi://open-settings"], false),
        (
            &["openlogi-desktop", "--install-udev-rules", "--force"],
            false,
        ),
        (&["openlogi-desktop", "--", "--install-udev-rules"], false),
    ];
    for (args, expected) in cases {
        assert_eq!(
            is_install_request(args.iter().map(OsString::from)),
            expected,
            "{args:?}"
        );
    }
}
