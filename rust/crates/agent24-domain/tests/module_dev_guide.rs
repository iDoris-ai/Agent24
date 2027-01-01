//! The manifest printed in docs/MODULE-DEV-GUIDE.md is what a first-time
//! module author copies, so it has to pass the real parser.

#![allow(clippy::expect_used)]

const GUIDE: &str = include_str!("../../../../docs/MODULE-DEV-GUIDE.md");

#[test]
fn the_guides_example_manifest_parses() {
    let start = GUIDE.find("```yaml\n").expect("the guide has a yaml block") + "```yaml\n".len();
    let yaml = &GUIDE[start..start + GUIDE[start..].find("```").expect("the block is closed")];
    agent24_domain::DomainOsManifest::from_yaml(yaml)
        .expect("the guide's example is a valid manifest");
}
