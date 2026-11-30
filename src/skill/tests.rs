#![expect(
    clippy::unwrap_used,
    reason = "a test asserts, so a panic is how it reports the failure"
)]

use super::*;

fn skill(name: &str, directory: &str) -> Skill {
    Skill::new(
        SkillName::new(name).unwrap(),
        "Check a diff against the house rules",
        directory,
        SkillMeta::default(),
    )
    .unwrap()
}

#[test]
fn a_name_follows_the_specification() {
    assert!(SkillName::new("review").is_ok());
    assert!(SkillName::new("pdf-2-tables").is_ok());

    for invalid in [
        "",
        "-lead",
        "trail-",
        "two--hyphen",
        "Under_Score",
        "has space",
        "É",
    ] {
        assert!(SkillName::new(invalid).is_err(), "accepted {invalid:?}");
    }
    assert!(SkillName::new("a".repeat(65)).is_err());
}

#[test]
fn a_description_is_required_and_bounded() {
    let name = SkillName::new("review").unwrap();
    assert!(Skill::new(name.clone(), "", "/srv/review", SkillMeta::default()).is_err());
    assert!(
        Skill::new(
            name.clone(),
            "d".repeat(1025),
            "/srv/review",
            SkillMeta::default()
        )
        .is_err()
    );
    assert!(Skill::new(name, "d".repeat(1024), "/srv/review", SkillMeta::default()).is_ok());
}

#[test]
fn a_directory_must_be_rooted() {
    // Rooted, not "absolute": `/srv/review` names no drive and is still not read against a working
    // directory, while `review` is. `is_absolute()` would have refused the first on Windows, which
    // is how this test found the difference.
    let name = SkillName::new("review").unwrap();
    let error = Skill::new(name.clone(), "one line", "review", SkillMeta::default()).unwrap_err();
    assert_eq!(error.field.as_deref(), Some("directory"));

    assert!(Skill::new(name, "one line", "/srv/review", SkillMeta::default()).is_ok());
}

#[test]
fn the_entry_point_is_the_file_the_specification_names() {
    let skill = skill("review", "/srv/skills/review");
    assert!(skill.entry().ends_with("SKILL.md"), "{}", skill.entry());
    assert!(
        skill.entry().starts_with("/srv/skills/review"),
        "{}",
        skill.entry()
    );
}

#[test]
fn a_resource_stays_inside_the_directory() {
    let skill = skill("review", "/srv/skills/review");
    let ok = skill.resource("scripts/validate.py").unwrap();
    assert!(ok.starts_with("/srv/skills/review"), "{ok}");
    assert!(ok.ends_with("validate.py"), "{ok}");

    for outside in ["/etc/passwd", "../other/SKILL.md", "scripts/../../escape"] {
        let error = skill.resource(outside).unwrap_err();
        assert_eq!(error.field.as_deref(), Some("relative"), "{outside}");
    }
}

struct Catalogue;

impl SkillIndex for Catalogue {
    fn list(&self) -> Vec<Skill> {
        vec![
            skill("review", "/srv/skills/review"),
            Skill::new(
                SkillName::new("release").unwrap(),
                "Cut a version and write its notes",
                "/srv/skills/release",
                SkillMeta::default(),
            )
            .unwrap(),
        ]
    }
}

#[test]
fn a_catalogue_is_a_list_and_a_search_with_no_body() {
    let index = Catalogue;
    assert_eq!(index.list().len(), 2);
    assert_eq!(index.search("RELEASE").len(), 1);
    assert_eq!(index.search("house rules")[0].name.as_str(), "review");
    assert!(index.search("nothing matches this").is_empty());
}

#[test]
fn the_optional_fields_survive_a_round_trip() {
    let skill = Skill::new(
        SkillName::new("review").unwrap(),
        "Check a diff",
        "/srv/review",
        SkillMeta {
            license: Some("Apache-2.0".to_owned()),
            compatibility: Some("Requires python3".to_owned()),
            metadata: [("version".to_owned(), "2.1".to_owned())].into(),
        },
    )
    .unwrap();
    let json = serde_json::to_string(&skill).unwrap();
    let back: Skill = serde_json::from_str(&json).unwrap();
    assert_eq!(back, skill);
    assert_eq!(back.meta.metadata["version"], "2.1");
}
