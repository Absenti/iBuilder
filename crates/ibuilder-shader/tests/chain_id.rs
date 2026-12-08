//! The chain this stage implements (`ibuilder_shader::CHAIN`) is the one `scripts/rust-shader-chain.txt` names (package-ipa.sh pairs a host with the app only when the host's chain
//! is that file's), and a build asked for another chain is refused by name.

#[test]
fn the_scripts_file_names_the_chain_this_stage_implements() {
    let p = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../scripts/rust-shader-chain.txt"
    );
    let text = std::fs::read_to_string(p).expect("scripts/rust-shader-chain.txt");
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .expect("a chain line");
    assert_eq!(
        line,
        ibuilder_shader::CHAIN,
        "scripts/rust-shader-chain.txt and ibuilder_shader::CHAIN disagree"
    );
}

#[test]
fn another_chain_is_refused_by_name() {
    assert!(ibuilder_shader::chain_mismatch(ibuilder_shader::CHAIN).is_none());
    let why = ibuilder_shader::chain_mismatch("6c53446391cc").expect("refused");
    assert!(
        why.contains("6c53446391cc") && why.contains(ibuilder_shader::CHAIN),
        "{why}"
    );
}
