//! The engine binary's non-D-Bus modes.

use std::process::Command;

const ENGINE: &str = env!("CARGO_BIN_EXE_ibus-engine-nayuta");

#[test]
fn xml_prints_the_component_descriptor_verbatim() {
    let output = Command::new(ENGINE).arg("--xml").output().unwrap();
    assert!(output.status.success(), "--xml must succeed");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        include_str!("../data/nayuta.xml"),
        "--xml must print data/nayuta.xml unchanged"
    );
}

#[test]
fn help_documents_the_supported_modes() {
    let output = Command::new(ENGINE).arg("--help").output().unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for flag in ["--ibus", "--xml", "--socket"] {
        assert!(help.contains(flag), "--help must document {flag}:\n{help}");
    }
}
