//! `ngintip project` and `ngintip ca`, run as the binary.

mod harness;
use harness::*;

#[test]
fn a_new_project_round_trips_through_info() {
    let dir = Dir::new("new");
    let p = project_path(&dir, "engagement");
    let out = run(&dir, &["project", "new", p.to_str().unwrap()]);
    out.ok();
    assert!(p.is_file(), "the file was not created");
    assert!(out.stdout.contains("created"), "{}", out.stdout);

    let info = run(&dir, &["project", "info", p.to_str().unwrap()]);
    info.ok();
    assert!(info.stdout.contains("flows            0"), "{}", info.stdout);
    assert!(info.stdout.contains("ws messages      0"), "{}", info.stdout);
}

#[test]
fn an_existing_project_is_not_replaced_without_being_told_to() {
    let dir = Dir::new("force");
    let p = make_project(&dir, "keep");
    let before = std::fs::metadata(&p).unwrap().len();

    run(&dir, &["project", "new", p.to_str().unwrap()]).failed();
    assert_eq!(std::fs::metadata(&p).unwrap().len(), before, "the file was written anyway");

    run(&dir, &["project", "new", p.to_str().unwrap(), "--force"]).ok();
}

#[test]
fn deleting_a_project_takes_an_explicit_yes() {
    let dir = Dir::new("del");
    let p = make_project(&dir, "wanted");

    let refused = run(&dir, &["project", "delete", p.to_str().unwrap()]);
    refused.failed();
    assert!(p.is_file(), "the project was deleted without --yes");
    assert!(refused.said().contains("--yes"), "the refusal did not say how to proceed: {}", refused.said());

    run(&dir, &["project", "delete", p.to_str().unwrap(), "--yes"]).ok();
    assert!(!p.exists(), "the project survived --yes");
}

#[test]
fn delete_refuses_a_path_that_is_not_a_project_even_with_yes() {
    // `--yes` is a person saying "I know what this does", not "I checked the path". A
    // completion or a paste can put anything here.
    let dir = Dir::new("delnot");
    let decoy = dir.join("notes.ngintip");
    std::fs::write(&decoy, b"these are not flows").unwrap();

    let out = run(&dir, &["project", "delete", decoy.to_str().unwrap(), "--yes"]);
    out.failed();
    assert!(decoy.is_file(), "a file that was not a project was deleted");
    assert!(out.said().contains("not a project"), "{}", out.said());
}

#[test]
fn reading_a_project_leaves_the_working_directory_alone() {
    // The engine guards this; here it is checked through the binary, because the guard
    // only holds if the subcommand actually takes the read-only path.
    let dir = Dir::new("ro");
    let p = make_project(&dir, "read");
    let working = dir.join("working");
    let before: Vec<_> = std::fs::read_dir(&working)
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();

    run(&dir, &["project", "info", p.to_str().unwrap()]).ok();
    run(&dir, &["project", "export", p.to_str().unwrap(), "-o", dir.join("x.har").to_str().unwrap()]).ok();

    let after: Vec<_> = std::fs::read_dir(&working)
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    assert_eq!(before, after, "looking at a project changed the working directory");
}

#[test]
fn a_file_that_is_not_a_project_is_refused_rather_than_half_read() {
    let dir = Dir::new("bad");
    let bad = dir.join("truncated.ngintip");
    std::fs::write(&bad, b"NGNTPC\x02not really compressed").unwrap();
    run(&dir, &["project", "info", bad.to_str().unwrap()]).failed();
    run(&dir, &["project", "export", bad.to_str().unwrap()]).failed();
}

#[test]
fn export_writes_har_and_burp_and_names_the_output_after_the_project() {
    let dir = Dir::new("export");
    let p = make_project(&dir, "out");

    run(&dir, &["project", "export", p.to_str().unwrap()]).ok();
    let har = dir.join("out.har");
    assert!(har.is_file(), "the default HAR name was not used");
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&har).unwrap()).expect("not JSON");
    assert!(v["log"]["entries"].is_array(), "not a HAR: {v}");

    run(&dir, &["project", "export", p.to_str().unwrap(), "--format", "burp"]).ok();
    let xml = std::fs::read_to_string(dir.join("out.xml")).expect("the default Burp name was not used");
    assert!(xml.starts_with("<?xml"), "not XML: {}", &xml[..xml.len().min(60)]);
}

#[test]
fn the_ca_is_written_where_it_is_said_to_be_and_the_key_is_never_printed() {
    let dir = Dir::new("ca");
    let info = run(&dir, &["ca", "info"]);
    info.ok();
    assert!(dir.join("ca.pem").is_file(), "ca info did not leave a certificate behind");

    let exported = run(&dir, &["ca", "export"]);
    exported.ok();
    assert!(exported.stdout.contains("BEGIN CERTIFICATE"), "no certificate on stdout");
    // The certificate is meant to be handed out; the key never is.
    assert!(!exported.said().contains("PRIVATE KEY"), "the private key was printed");

    let to_file = dir.join("exported.pem");
    run(&dir, &["ca", "export", "-o", to_file.to_str().unwrap()]).ok();
    assert_eq!(
        std::fs::read_to_string(&to_file).unwrap(),
        exported.stdout,
        "the file and standard output disagreed about the certificate",
    );
}

#[test]
fn a_project_that_does_not_exist_is_named_in_the_error() {
    let dir = Dir::new("missing");
    let p = dir.join("nope.ngintip");
    for args in [
        vec!["project", "info", p.to_str().unwrap()],
        vec!["project", "export", p.to_str().unwrap()],
        vec!["project", "delete", p.to_str().unwrap(), "--yes"],
        vec!["proxy", "--project", p.to_str().unwrap()],
    ] {
        let out = run(&dir, &args);
        out.failed();
        assert!(out.said().contains("nope.ngintip"), "{:?} did not name the file: {}", args, out.said());
    }
}
