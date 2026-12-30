use std::sync::LazyLock;

use regex::Regex;

use super::{RawPosting, SkillDefinition, SkillTaxonomy};
use crate::text::{lines, trim};

crate::named_enum! {
    /// Ordered from strongest to weakest evidence.
    pub enum SkillRequirementLevel {
        Required => "REQUIRED",
        Preferred => "PREFERRED",
        Mentioned => "MENTIONED",
    }
}

crate::named_enum! {
    pub enum RoleCategory {
        Backend => "BACKEND",
        Frontend => "FRONTEND",
        Fullstack => "FULLSTACK",
        Mobile => "MOBILE",
        Data => "DATA",
        Devops => "DEVOPS",
        Design => "DESIGN",
        Product => "PRODUCT",
        Qa => "QA",
        Unknown => "UNKNOWN",
    }
}

crate::named_enum! {
    pub enum EmploymentType {
        FullTime => "FULL_TIME",
        PartTime => "PART_TIME",
        Contract => "CONTRACT",
        Internship => "INTERNSHIP",
        Unknown => "UNKNOWN",
    }
}

crate::named_enum! {
    pub enum RemotePolicy {
        Remote => "REMOTE",
        Hybrid => "HYBRID",
        Onsite => "ONSITE",
        Unknown => "UNKNOWN",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassifiedValue<T> {
    pub value: T,
    pub raw_value: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NormalizedLocation {
    pub display_name: String,
    pub search_value: String,
}

/// `slug` is absent for evidence that names no catalogued skill.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillMention {
    pub slug: Option<String>,
    pub text: String,
    pub level: SkillRequirementLevel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostingClassification {
    pub taxonomy_version: i32,
    pub skills: Vec<SkillMention>,
    pub role: ClassifiedValue<RoleCategory>,
    pub employment: ClassifiedValue<EmploymentType>,
    pub remote: ClassifiedValue<RemotePolicy>,
    pub location: Option<NormalizedLocation>,
}

/// Hints are authoritative for employment, remote policy and location; absent, conflicting or
/// unsupported hints stay `Unknown` with their original value. The role uses the title only.
///
/// Skills use section headings, then clause hints (negated, preferred, then required), then
/// `Mentioned`. Repeated skills keep the strongest level. Unrecognized clauses in skill or
/// qualification sections are retained without a slug.
pub fn classify_posting(raw: &RawPosting, taxonomy: &SkillTaxonomy) -> PostingClassification {
    let title = raw.title().to_lowercase();
    let mut roles = ROLE_PATTERNS.iter().filter(|(_, pattern)| pattern.is_match(&title)).map(|(role, _)| *role);
    let role = match (roles.next(), roles.next()) {
        (Some(role), None) => role,
        _ => RoleCategory::Unknown,
    };
    PostingClassification {
        taxonomy_version: taxonomy.version(),
        skills: classify_skills(raw, taxonomy),
        role: ClassifiedValue { value: role, raw_value: Some(raw.title().to_owned()) },
        employment: classify_hint(raw.employment_hint.as_deref(), employment_type, EmploymentType::Unknown),
        remote: classify_hint(raw.remote_hint.as_deref(), remote_policy, RemotePolicy::Unknown),
        location: raw.location_hint.as_deref().map(compact_whitespace).filter(|name| !name.is_empty()).map(|name| {
            let key = name.to_lowercase();
            NormalizedLocation { search_value: canonical_location(&key).map_or(key, str::to_owned), display_name: name }
        }),
    }
}

fn classify_skills(raw: &RawPosting, taxonomy: &SkillTaxonomy) -> Vec<SkillMention> {
    let mut known: Vec<SkillMention> = Vec::new();
    let mut unknown: Vec<SkillMention> = Vec::new();
    let mut section = SkillRequirementLevel::Mentioned;
    let mut retain_unknown = false;
    let text = format!("{}\n{}", raw.title(), raw.description_text);
    for original in lines(&text) {
        let line = trim(original).trim_start_matches(['#', ' ', '*', '-', '•']).trim_end_matches('*');
        let (heading, after_heading) = line.split_once(':').unwrap_or((line, ""));
        let content = match section_heading(&trim(heading).to_lowercase()) {
            Some((level, collects_skills)) => {
                section = level;
                retain_unknown = collects_skills;
                after_heading
            }
            None => line,
        };
        for (clause, level) in qualified_clauses(content, section) {
            let found = find_mentions(taxonomy, clause);
            if found.is_empty() && retain_unknown {
                let mention = SkillMention { slug: None, text: clause.to_owned(), level };
                if !unknown.contains(&mention) {
                    unknown.push(mention);
                }
            }
            for (skill, evidence) in found {
                let mention = SkillMention { slug: Some(skill.slug().to_owned()), text: evidence.to_owned(), level };
                match known.iter_mut().find(|previous| previous.slug == mention.slug) {
                    None => known.push(mention),
                    Some(previous) if level < previous.level => *previous = mention,
                    Some(_) => {}
                }
            }
        }
    }
    known.extend(unknown);
    known
}

fn classify_hint<T>(hint: Option<&str>, classify: fn(&str) -> Option<T>, unknown: T) -> ClassifiedValue<T> {
    let key = hint.map(|hint| compact_whitespace(hint).to_lowercase().replace('_', "-"));
    ClassifiedValue { value: key.as_deref().and_then(classify).unwrap_or(unknown), raw_value: hint.map(str::to_owned) }
}

fn compact_whitespace(value: &str) -> String {
    static WHITESPACE: LazyLock<Regex> = LazyLock::new(|| pattern(r"\s+"));
    WHITESPACE.replace_all(trim(value), " ").into_owned()
}

fn explicit_requirement(text: &str) -> Option<SkillRequirementLevel> {
    if NEGATED_REQUIREMENT.is_match(text) {
        Some(SkillRequirementLevel::Mentioned)
    } else if PREFERRED_HINT.is_match(text) {
        Some(SkillRequirementLevel::Preferred)
    } else if REQUIRED_HINT.is_match(text) {
        Some(SkillRequirementLevel::Required)
    } else {
        None
    }
}

/// A suffix closes the pending list: "Java, Kotlin required" qualifies both members. An already
/// qualified member closes its own group, so "Java required, Kotlin preferred" keeps two levels.
/// Sentence, semicolon and contrast boundaries never share a qualifier.
fn qualified_clauses(text: &str, fallback: SkillRequirementLevel) -> Vec<(&str, SkillRequirementLevel)> {
    let mut clauses = Vec::new();
    for sentence in sentences(text) {
        let mut pending = Vec::new();
        for member in LIST_SEPARATOR.split(sentence).map(trim).filter(|member| !member.is_empty()) {
            pending.push(member);
            if explicit_requirement(member).is_some() {
                let level = explicit_requirement(&pending.join(" and ")).unwrap_or(fallback);
                clauses.extend(pending.drain(..).map(|clause| (clause, level)));
            }
        }
        clauses.extend(pending.into_iter().map(|clause| (clause, fallback)));
    }
    clauses
}

fn sentences(text: &str) -> Vec<&str> {
    let mut sentences = Vec::new();
    let mut start = 0;
    for boundary in CLAUSE_BOUNDARY.find_iter(text) {
        let keeps_punctuation = boundary.as_str().starts_with(['.', '!', '?']);
        sentences.push(&text[start..boundary.start() + usize::from(keeps_punctuation)]);
        start = boundary.end();
    }
    sentences.push(&text[start..]);
    sentences
}

fn find_mentions<'a, 't>(taxonomy: &'a SkillTaxonomy, text: &'t str) -> Vec<(&'a SkillDefinition, &'t str)> {
    let mention = |skill: &'a SkillDefinition| {
        let evidence = skill.patterns().iter().find_map(|(alias, pattern)| find_alias(alias, pattern, text))?;
        Some((skill, evidence))
    };
    taxonomy.skills().iter().filter_map(mention).collect()
}

/// Punctuation forms are atomic: C must not match C++ or C#, and Go must not match Go-to-market.
/// Korean postpositions may follow a name directly.
fn find_alias<'t>(alias: &str, pattern: &Regex, text: &'t str) -> Option<&'t str> {
    let mut start = 0;
    while let Some(found) = pattern.find_at(text, start) {
        let (before, after) = (&text[..found.start()], &text[found.end()..]);
        if !NAME_BEFORE.is_match(before) && NAME_END.is_match(after) {
            let technical = match alias {
                "Go" | "React" => is_technical_mention(before, after),
                "Spring" | "REST" => found.as_str() == alias || is_technical_mention(before, after),
                _ => true,
            };
            if technical {
                return Some(found.as_str());
            }
        }
        start = found.start() + text[found.start()..].chars().next().map_or(1, char::len_utf8);
    }
    None
}

/// Section importance cannot establish whether an everyday word names a technology.
fn is_technical_mention(before: &str, after: &str) -> bool {
    let stands_alone = trim(before).is_empty() && trim(after).trim_end_matches(['.', '!']).is_empty();
    stands_alone || TECHNICAL_BEFORE.is_match(before) || TECHNICAL_AFTER.is_match(after)
}

fn section_heading(heading: &str) -> Option<(SkillRequirementLevel, bool)> {
    match heading {
        "requirements"
        | "required"
        | "qualifications"
        | "minimum qualifications"
        | "자격요건"
        | "자격 요건"
        | "필수요건"
        | "필수 요건"
        | "지원자격" => Some((SkillRequirementLevel::Required, true)),
        "preferred" | "preferred qualifications" | "nice to have" | "우대사항" | "우대 사항" => {
            Some((SkillRequirementLevel::Preferred, true))
        }
        "skills" | "tech stack" | "기술스택" | "기술 스택" | "사용 기술" => {
            Some((SkillRequirementLevel::Mentioned, true))
        }
        "responsibilities" | "what you will do" | "benefits" | "about us" | "담당업무" | "주요업무" | "복리후생"
        | "회사소개" => Some((SkillRequirementLevel::Mentioned, false)),
        _ => None,
    }
}

fn employment_type(key: &str) -> Option<EmploymentType> {
    match key {
        "full-time" | "full time" | "정규직" => Some(EmploymentType::FullTime),
        "part-time" | "part time" | "파트타임" => Some(EmploymentType::PartTime),
        "contract" | "contractor" | "계약직" => Some(EmploymentType::Contract),
        "internship" | "intern" | "인턴" => Some(EmploymentType::Internship),
        _ => None,
    }
}

fn remote_policy(key: &str) -> Option<RemotePolicy> {
    match key {
        "remote" | "fully remote" | "재택근무" | "원격근무" => Some(RemotePolicy::Remote),
        "hybrid" | "하이브리드" => Some(RemotePolicy::Hybrid),
        "onsite" | "on-site" | "출근" | "사무실 근무" => Some(RemotePolicy::Onsite),
        _ => None,
    }
}

fn canonical_location(key: &str) -> Option<&'static str> {
    match key {
        "서울" | "서울특별시" | "seoul" => Some("seoul"),
        "부산" | "부산광역시" | "busan" => Some("busan"),
        "경기" | "경기도" | "gyeonggi" => Some("gyeonggi"),
        _ => None,
    }
}

/// Word boundaries and whitespace are ASCII-only so Hangul may directly follow a Latin word.
fn pattern(source: &str) -> Regex {
    let ascii = source.replace(r"\b", r"(?-u:\b)").replace(r"\s", r"(?-u:\s)");
    Regex::new(&ascii).expect("classification patterns are valid")
}

static CLAUSE_BOUNDARY: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i);|[.!?]\s+|\s+(?:but|하지만)\s+"));
static LIST_SEPARATOR: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)[,/]|\s+(?:and|및)\s+"));
static PREFERRED_HINT: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)\b(?:preferred|nice to have|optional)\b|우대"));
static REQUIRED_HINT: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)\b(?:required|must have|essential)\b|필수"));
static NEGATED_REQUIREMENT: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?i)\bnot (?:required|essential)\b|\bno\s+.+\b(?:experience|knowledge)\s+(?:is\s+)?required\b|필수(?:가|는)?\s*아",
    )
});
static ROLE_PATTERNS: LazyLock<Vec<(RoleCategory, Regex)>> = LazyLock::new(|| {
    [
        (RoleCategory::Backend, r"\b(?:back[- ]?end|server[- ]side)\b|백엔드|서버 개발"),
        (RoleCategory::Frontend, r"\b(?:front[- ]?end)\b|프론트엔드"),
        (RoleCategory::Fullstack, r"\bfull[- ]?stack\b|풀스택"),
        (RoleCategory::Mobile, r"\b(?:mobile|ios|android|flutter)\b|모바일|안드로이드"),
        (RoleCategory::Data, r"\b(?:data|machine learning|ml|ai)\b|데이터|머신러닝|인공지능"),
        (RoleCategory::Devops, r"\b(?:devops|sre|infrastructure)\b|인프라"),
        (RoleCategory::Design, r"\b(?:designer|design)\b|디자이너"),
        (RoleCategory::Product, r"\b(?:product manager|product owner)\b|프로덕트 매니저|기획자"),
        (RoleCategory::Qa, r"\b(?:qa|quality assurance|test engineer)\b|품질"),
    ]
    .map(|(role, source)| (role, pattern(source)))
    .into()
});
static NAME_BEFORE: LazyLock<Regex> = LazyLock::new(|| pattern(r"[\p{L}\p{N}_+#.]$"));
static NAME_END: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^(?:$|[^\p{L}\p{N}_+#.\-]|(?:과|와|을|를|은|는|이|가|로|으로)(?:\s|$)|\.(?:\s|$))"));
static TECHNICAL_BEFORE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i)\b(?:with|using|in|of|required|preferred)\s+$"));
static TECHNICAL_AFTER: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?i)^(?:과|와|을|를|은|는|이|가|로|으로)?\s+(?:(?:developer|engineer|programming|language|framework|experience|knowledge)\b|(?:is\s+)?(?:required|preferred|optional|not\s+required)\b|개발|경험|사용|필수|우대)",
    )
});
