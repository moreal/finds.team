use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use crate::text::{is_blank, trim, utf16_len};
use crate::{Invalid, require};

#[derive(Clone, Debug)]
pub struct SkillDefinition {
    slug: String,
    display_name: String,
    aliases: Vec<String>,
    /// Longest alias first, so the most specific spelling is kept as evidence.
    patterns: Vec<(String, Regex)>,
}

impl SkillDefinition {
    fn new(slug: String, aliases: Vec<String>) -> Result<Self, Invalid> {
        let display_name = aliases.first().cloned().ok_or(Invalid("Malformed taxonomy entry"))?;
        let mut ordered = aliases.clone();
        ordered.sort_by_key(|alias| std::cmp::Reverse(utf16_len(alias)));
        let patterns = ordered
            .into_iter()
            .map(|alias| {
                let pattern = Regex::new(&format!("(?i){}", regex::escape(&alias)));
                pattern.map(|pattern| (alias, pattern)).map_err(|_| Invalid("Malformed taxonomy entry"))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { slug, display_name, aliases, patterns })
    }

    pub fn slug(&self) -> &str {
        &self.slug
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    pub fn aliases(&self) -> &[String] {
        &self.aliases
    }

    pub(super) fn patterns(&self) -> &[(String, Regex)] {
        &self.patterns
    }
}

/// An immutable catalog snapshot. Loading accepts catalog text; classification never does I/O.
#[derive(Debug)]
pub struct SkillTaxonomy {
    version: i32,
    skills: Vec<SkillDefinition>,
    by_alias: HashMap<String, usize>,
}

impl SkillTaxonomy {
    pub fn v1() -> &'static SkillTaxonomy {
        static V1: LazyLock<SkillTaxonomy> = LazyLock::new(|| {
            SkillTaxonomy::from_yaml(include_str!("skills.yaml")).expect("the bundled skill catalog is valid")
        });
        &V1
    }

    /// Accepts only the versioned YAML subset `slug: ["Display name", "alias", …]`.
    pub fn from_yaml(text: &str) -> Result<Self, Invalid> {
        let mut lines = text.lines().filter(|line| !is_blank(line));
        require(
            lines.next() == Some("version: 1") && lines.next() == Some("skills:"),
            "Unsupported or malformed taxonomy version",
        )?;
        let skills = lines.map(parse_entry).collect::<Result<Vec<_>, _>>()?;
        require(!skills.is_empty(), "Unsupported or malformed taxonomy version")?;
        let mut by_alias = HashMap::new();
        for (index, skill) in skills.iter().enumerate() {
            require(!skills[..index].iter().any(|other| other.slug == skill.slug), "Duplicate skill slug")?;
            for alias in skill.aliases.iter().chain([&skill.slug]) {
                let previous = by_alias.insert(trim(alias).to_lowercase(), index);
                require(previous.is_none_or(|previous| previous == index), "Ambiguous skill alias")?;
            }
        }
        Ok(Self { version: 1, skills, by_alias })
    }

    pub fn version(&self) -> i32 {
        self.version
    }

    pub fn skills(&self) -> &[SkillDefinition] {
        &self.skills
    }

    pub fn resolve(&self, alias: &str) -> Option<&SkillDefinition> {
        self.by_alias.get(&trim(alias).to_lowercase()).map(|index| &self.skills[*index])
    }

    pub fn skill(&self, slug: &str) -> Option<&SkillDefinition> {
        self.skills.iter().find(|skill| skill.slug == slug)
    }
}

fn parse_entry(line: &str) -> Result<SkillDefinition, Invalid> {
    const MALFORMED: Invalid = Invalid("Malformed taxonomy entry");
    let (slug, list) = line.strip_prefix("  ").and_then(|entry| entry.split_once(": [")).ok_or(MALFORMED)?;
    let valid_slug = slug.starts_with(|c: char| c.is_ascii_lowercase())
        && slug.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    require(valid_slug, MALFORMED.0)?;
    let aliases = list
        .strip_suffix(']')
        .ok_or(MALFORMED)?
        .split(", ")
        .map(|quoted| {
            quoted
                .strip_prefix('"')
                .and_then(|alias| alias.strip_suffix('"'))
                .filter(|alias| !alias.is_empty() && !alias.contains(['"', '\\']))
                .map(str::to_owned)
                .ok_or(MALFORMED)
        })
        .collect::<Result<_, _>>()?;
    SkillDefinition::new(slug.to_owned(), aliases)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_and_korean_aliases_resolve_to_canonical_skills() {
        let taxonomy = SkillTaxonomy::v1();
        for (alias, slug) in [
            ("코틀린", "kotlin"),
            ("스프링", "spring"),
            ("자바스크립트", "javascript"),
            ("솔리드JS", "solidjs"),
            ("노드js", "nodejs"),
            ("C언어", "c"),
            ("씨플러스플러스", "cpp"),
            ("몽고DB", "mongodb"),
            ("아마존 웹 서비스", "aws"),
            ("구글 클라우드", "gcp"),
            ("C++", "cpp"),
            ("C#", "csharp"),
            (".NET", "dotnet"),
            ("Node.js", "nodejs"),
            ("K8s", "kubernetes"),
            ("Postgres", "postgresql"),
            ("Golang", "go"),
        ] {
            assert_eq!(taxonomy.resolve(&format!(" {alias} ")).map(SkillDefinition::slug), Some(slug), "{alias}");
        }
        assert_eq!(taxonomy.skills().len(), 41);
        for skill in taxonomy.skills() {
            assert_eq!(taxonomy.resolve(skill.display_name()).unwrap().slug(), skill.slug());
            assert_eq!(taxonomy.skill(skill.slug()).unwrap().slug(), skill.slug());
        }
        assert!(taxonomy.resolve("FutureDB").is_none());
        assert!(taxonomy.skill("코틀린").is_none());
    }

    #[test]
    fn malformed_catalogs_are_rejected() {
        for text in [
            "version: 999\nskills:\n",
            "version: 1\nskills:\n",
            "version: 1\nskills:\n  Kotlin: [\"Kotlin\"]",
            "version: 1\nskills:\n  kotlin: []",
            "version: 1\nskills:\n  a: [\"A\"]\n  a: [\"B\"]",
            "version: 1\nskills:\n  a: [\"A\"]\n  b: [\"a\"]",
        ] {
            assert!(SkillTaxonomy::from_yaml(text).is_err(), "{text}");
        }
    }
}
