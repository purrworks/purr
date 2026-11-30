//! A catalogue built by walking a directory of `SKILL.md` files.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::{Error, Result};
use crate::skill::{Query, Skill, SkillIndex, SkillMeta, SkillName};

/// The entry point every skill directory has.
const ENTRY: &str = "SKILL.md";

/// The fence that opens and closes a frontmatter block.
const FENCE: &str = "---";

/// A catalogue read from a directory.
///
/// Read **once**, at [`Directory::open`]: the frontmatter is parsed then, so a broken entry is reported
/// where the caller can act on it, rather than on the turn that needed the skill. Asking the catalogue
/// questions afterwards touches no files, which is what makes it safe to render on every turn.
///
/// It is a snapshot. A skill added afterwards is not in it; open the directory again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directory {
    skills: Vec<Skill>,
}

impl Directory {
    /// Read every skill under `root`.
    ///
    /// A subdirectory counts as a skill when it holds `SKILL.md`. Anything else is skipped, because a
    /// skills root may also hold a `README` or a shared `scripts/` — those are not claims to be a
    /// skill. A `SKILL.md` that cannot be parsed is an **error** rather than a skip: it does claim to
    /// be one, and dropping it would leave an agent wondering why a skill it was told about never
    /// appears.
    ///
    /// A relative `root` is resolved against the working directory, because [`Skill::directory`] must
    /// be rooted: a path read against a working directory the reader does not have names nothing.
    ///
    /// # Errors
    ///
    /// The root cannot be read or is not a directory, an entry has no frontmatter, the frontmatter is
    /// not valid YAML or lacks a required field, or a required field breaks the specification's rules.
    ///
    /// Two directories cannot claim the same name: a name must equal its directory, and the entries of
    /// one directory are unique. Precedence between *roots* is [`Sources`](crate::skill::Sources),
    /// which is told the order.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        let root = if root.is_absolute() {
            root
        } else {
            std::env::current_dir()
                .map_err(|error| {
                    Error::invalid(format!("cannot resolve the skills root: {error}")).at("root")
                })?
                .join(root)
        };

        let entries =
            fs::read_dir(&root).map_err(|error| unreadable("the skills root", &root, error))?;
        let mut skills = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| unreadable("the skills root", &root, error))?;
            let path = entry.path();
            // `is_dir` follows a symlink, which is how people share one skill between two roots. It
            // does not recurse, so a link cannot walk this into a cycle.
            if !path.is_dir() || !path.join(ENTRY).is_file() {
                continue;
            }
            let source = fs::read_to_string(path.join(ENTRY))
                .map_err(|error| unreadable("a skill", &path, error))?;
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| {
                    Error::invalid(format!("{}: a skill directory has no name", path.display()))
                        .at("directory")
                })?;
            skills.push(parse(name, &path, &source)?);
        }

        // Declared order, because a prompt renders this list: two runs must not shuffle the same
        // skills, or a cached prefix of the conversation stops matching.
        skills.sort_by(|left, right| left.name.cmp(&right.name));

        Ok(Self { skills })
    }

    /// The snapshot, for a caller that wants to hold it.
    #[must_use]
    pub fn skills(&self) -> &[Skill] {
        &self.skills
    }
}

impl SkillIndex for Directory {
    fn search(&self, query: Query<'_>) -> Result<Vec<Skill>> {
        let text = query.text.to_lowercase();
        let matched = self.skills.iter().filter(|skill| {
            text.is_empty()
                || skill.name.as_str().contains(&text)
                || skill.description.to_lowercase().contains(&text)
        });
        Ok(match query.limit {
            Some(limit) => matched.skip(query.offset).take(limit).cloned().collect(),
            None => matched.skip(query.offset).cloned().collect(),
        })
    }

    fn list(&self) -> Result<Vec<Skill>> {
        Ok(self.skills.clone())
    }
}

/// The fields the specification defines. Anything else is ignored, because the specification allows
/// extensions and a reader that rejected them would refuse valid skills.
#[derive(Debug, Deserialize)]
struct Frontmatter {
    name: String,
    description: String,
    #[serde(default)]
    license: Option<String>,
    #[serde(default)]
    compatibility: Option<String>,
    #[serde(default)]
    metadata: BTreeMap<String, yaml_serde::Value>,
}

/// Read one skill from the text of its `SKILL.md`.
///
/// Separate from [`Directory::open`] so the rules are testable without a filesystem: everything below
/// is a decision about one file, and the filesystem only decides which files to hand over.
fn parse(directory: &str, path: &Path, source: &str) -> Result<Skill> {
    let frontmatter = frontmatter_of(source).ok_or_else(|| {
        Error::invalid(format!(
            "{}: a skill opens with a `{FENCE}` frontmatter block",
            path.join(ENTRY).display()
        ))
        .at("frontmatter")
    })?;

    let parsed: Frontmatter = yaml_serde::from_str(frontmatter).map_err(|error| {
        Error::invalid(format!("{}: {error}", path.join(ENTRY).display())).at("frontmatter")
    })?;

    // The specification requires the two to agree. If they did not, `name` would point at one place
    // and `directory` at another, and which one a caller trusted would be luck.
    if parsed.name != directory {
        return Err(Error::invalid(format!(
            "{}: the frontmatter says `{}` but the directory is `{directory}`",
            path.join(ENTRY).display(),
            parsed.name
        ))
        .at("name"));
    }

    let mut metadata = BTreeMap::new();
    for (key, value) in &parsed.metadata {
        metadata.insert(key.clone(), scalar(value, path, key)?);
    }

    let name = SkillName::new(parsed.name).map_err(|error| located(error, path))?;
    let meta = SkillMeta {
        license: parsed.license,
        compatibility: parsed.compatibility,
        metadata,
    };
    Skill::new(name, parsed.description, path.display().to_string(), meta)
        .map_err(|error| located(error, path))
}

/// The text between the fences, if the file opens with one.
fn frontmatter_of(source: &str) -> Option<&str> {
    let opening = source.lines().next()?;
    if opening.trim_end() != FENCE {
        return None;
    }
    let rest = &source[source.find('\n')? + 1..];

    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == FENCE {
            return Some(&rest[..offset]);
        }
        offset += line.len();
    }
    None
}

/// A metadata value as written.
///
/// The specification says these are strings, but `version: 2.1` is a YAML float and a scanner that
/// refused it would reject a skill over a quoting habit. Scalars are kept as their text; a nested
/// structure is an error, because flattening it would invent a notation the author did not write.
fn scalar(value: &yaml_serde::Value, path: &Path, key: &str) -> Result<String> {
    match value {
        yaml_serde::Value::String(text) => Ok(text.clone()),
        yaml_serde::Value::Number(number) => Ok(number.to_string()),
        yaml_serde::Value::Bool(flag) => Ok(flag.to_string()),
        _ => Err(Error::invalid(format!(
            "{}: metadata `{key}` is a nested structure; the specification allows scalars",
            path.join(ENTRY).display()
        ))
        .at("metadata")),
    }
}

/// Put the file a failure came from in front of its message.
///
/// [`Skill::new`] and [`SkillName::new`] do not know where their input came from, and a rule broken
/// inside one of a hundred files is unfindable without the path.
fn located(error: Error, path: &Path) -> Error {
    Error {
        message: format!("{}: {}", path.join(ENTRY).display(), error.message),
        ..error
    }
}

/// A filesystem failure, with the path it happened on.
fn unreadable(what: &str, path: &Path, error: std::io::Error) -> Error {
    Error::invalid(format!("cannot read {what} at {}: {error}", path.display())).at("directory")
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    reason = "a test asserts, so a panic is how it reports the failure"
)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn skill_md(frontmatter: &str) -> String {
        format!("---\n{frontmatter}---\n\n# Body\n\nAnything here.\n")
    }

    fn parse_named(name: &str, frontmatter: &str) -> Result<Skill> {
        parse(
            name,
            Path::new(&format!("/srv/skills/{name}")),
            &skill_md(frontmatter),
        )
    }

    #[test]
    fn the_required_fields_are_read_and_the_optional_ones_kept() {
        let skill = parse_named(
            "pdf-tables",
            "name: pdf-tables\ndescription: Extract tables\ndescription_extra: ignored\nlicense: MIT\ncompatibility: Requires python3\nmetadata:\n  version: 2.1\n  stable: true\n",
        )
        .unwrap();

        assert_eq!(skill.name.as_str(), "pdf-tables");
        assert_eq!(skill.description, "Extract tables");
        // The separator is the platform's, so the rule is asserted as a rule: the entry point is
        // `SKILL.md` inside the skill's directory.
        assert_eq!(skill.directory, "/srv/skills/pdf-tables");
        assert!(
            skill.entry().starts_with(&skill.directory),
            "{}",
            skill.entry()
        );
        assert_eq!(
            Path::new(&skill.entry())
                .file_name()
                .and_then(|name| name.to_str()),
            Some("SKILL.md")
        );
        assert_eq!(skill.meta.license.as_deref(), Some("MIT"));
        assert_eq!(
            skill.meta.compatibility.as_deref(),
            Some("Requires python3")
        );
        assert_eq!(
            skill.meta.metadata["version"], "2.1",
            "a float is kept as text"
        );
        assert_eq!(skill.meta.metadata["stable"], "true");
    }

    #[test]
    fn a_name_that_disagrees_with_its_directory_is_refused() {
        // Otherwise `name` points at one place and `directory` at another, and which one a caller
        // trusted would be luck.
        let error = parse_named(
            "pdf-tables",
            "name: pdf-table\ndescription: Extract tables\n",
        )
        .unwrap_err();
        assert_eq!(error.field.as_deref(), Some("name"));
        assert!(error.message.contains("pdf-table"), "{}", error.message);
    }

    #[test]
    fn a_file_without_frontmatter_is_an_error_not_a_skip() {
        let error =
            parse("review", Path::new("/srv/skills/review"), "# Just a body\n").unwrap_err();
        assert_eq!(error.field.as_deref(), Some("frontmatter"));

        let unterminated = parse(
            "review",
            Path::new("/srv/skills/review"),
            "---\nname: review\ndescription: Check a diff\n",
        )
        .unwrap_err();
        assert_eq!(unterminated.field.as_deref(), Some("frontmatter"));
    }

    #[test]
    fn invalid_yaml_names_the_file() {
        let error = parse_named("review", "name: review\ndescription: [unclosed\n").unwrap_err();
        assert_eq!(error.field.as_deref(), Some("frontmatter"));
        assert!(
            error.message.contains("SKILL.md"),
            "a rule broken in one of a hundred files needs the path: {}",
            error.message
        );
    }

    #[test]
    fn a_required_field_that_breaks_the_specification_names_the_file() {
        // `SkillName`'s rules are the specification's; the error it raises must still say which file.
        let error = parse_named(
            "With Space",
            "name: With Space\ndescription: Check a diff\n",
        )
        .unwrap_err();
        assert_eq!(error.field.as_deref(), Some("name"));
        assert!(error.message.contains("SKILL.md"), "{}", error.message);

        let empty = parse_named("review", "name: review\ndescription: \"\"\n").unwrap_err();
        assert_eq!(empty.field.as_deref(), Some("description"));
    }

    #[test]
    fn metadata_must_be_scalars() {
        // Flattening a nested map would invent a notation the author did not write.
        let error = parse_named(
            "review",
            "name: review\ndescription: Check a diff\nmetadata:\n  nested:\n    key: value\n",
        )
        .unwrap_err();
        assert_eq!(error.field.as_deref(), Some("metadata"));
    }

    #[test]
    fn a_quoted_description_keeps_its_colons() {
        let skill = parse_named(
            "review",
            "name: review\ndescription: \"Review: check a diff\"\n",
        )
        .unwrap();
        assert_eq!(skill.description, "Review: check a diff");
    }

    /// A directory that removes itself.
    struct Root(PathBuf);

    impl Root {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "purr-skills-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn write(&self, relative: &str, contents: &str) -> PathBuf {
            let path = self.0.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents).unwrap();
            path
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_root_is_walked_and_a_directory_without_an_entry_is_not_a_skill() {
        let root = Root::new();
        root.write(
            "review/SKILL.md",
            &skill_md("name: review\ndescription: Check a diff\n"),
        );
        root.write(
            "release/SKILL.md",
            &skill_md("name: release\ndescription: Cut a version\n"),
        );
        root.write("README.md", "not a skill");
        root.write("scripts/helper.py", "print('shared')");
        root.write("empty/notes.txt", "a directory without SKILL.md");

        let directory = Directory::open(&root.0).unwrap();
        let names: Vec<_> = directory.skills().iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            ["release", "review"],
            "declared order, not disk order"
        );

        // The path it reports is the directory the entry lives in, and it is rooted.
        assert!(directory.skills()[1].directory.ends_with("review"));
        assert!(Path::new(&directory.skills()[1].directory).has_root());
    }

    #[test]
    fn a_broken_skill_fails_the_open_instead_of_disappearing() {
        let root = Root::new();
        root.write(
            "review/SKILL.md",
            &skill_md("name: review\ndescription: Check a diff\n"),
        );
        root.write("broken/SKILL.md", "# no frontmatter\n");

        let error = Directory::open(&root.0).unwrap_err();
        assert_eq!(error.field.as_deref(), Some("frontmatter"));
        assert!(error.message.contains("broken"), "{}", error.message);
    }

    #[test]
    fn a_second_directory_cannot_claim_an_existing_name() {
        // There is no separate duplicate check, because none is reachable: a name has to equal its
        // directory and a directory has one entry, so a second claim is always a mismatch. This pins
        // that the mismatch rule is what catches it, and that the message names the offender.
        let root = Root::new();
        root.write(
            "review/SKILL.md",
            &skill_md("name: review\ndescription: Check a diff\n"),
        );
        root.write(
            "review-copy/SKILL.md",
            &skill_md("name: review\ndescription: Duplicate\n"),
        );

        let error = Directory::open(&root.0).unwrap_err();
        assert_eq!(error.field.as_deref(), Some("name"));
        assert!(error.message.contains("review-copy"), "{}", error.message);
    }

    #[test]
    fn a_missing_root_is_an_error_not_an_empty_catalogue() {
        let error = Directory::open("/nonexistent/purr/skills").unwrap_err();
        assert_eq!(error.field.as_deref(), Some("directory"));
    }

    #[test]
    fn paging_applies_to_the_order_the_root_declares() {
        let root = Root::new();
        for name in ["alpha", "beta", "gamma"] {
            root.write(
                &format!("{name}/SKILL.md"),
                &skill_md(&format!("name: {name}\ndescription: Skill {name}\n")),
            );
        }
        let directory = Directory::open(&root.0).unwrap();

        let page = directory.search(Query::all().offset(1).limit(1)).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].name.as_str(), "beta");

        assert_eq!(directory.list().unwrap().len(), 3);
        assert_eq!(
            directory.search(Query::new("GAMMA")).unwrap().len(),
            1,
            "the query is case-insensitive"
        );
    }
}
