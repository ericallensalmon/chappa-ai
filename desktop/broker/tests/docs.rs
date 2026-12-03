//! The README's example of declaring services is a working `broker:`
//! section.

#[test]
fn the_readme_example_is_a_valid_broker_section() {
    let readme = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../README.md"),
    )
    .unwrap()
    .replace("\r\n", "\n");
    let start = readme
        .find("```yaml\nbroker:")
        .expect("the README shows a broker section");
    let body = &readme[start + "```yaml\n".len()..];
    let body = &body[..body.find("```").unwrap()];
    let v: serde_yaml::Value = serde_yaml::from_str(body).unwrap();
    let services = broker::policy::parse_section(&v["broker"]).unwrap();
    let names: Vec<&str> = services.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["metrics", "tracker"]);
    let metrics = &services[0];
    let cli = metrics.def.cli.as_ref().unwrap();
    assert_eq!(cli.login, ["auth", "login"]);
    assert_eq!(cli.profile_env, ["METRICS_CONFIG_DIR"]);
}
