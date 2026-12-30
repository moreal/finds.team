use std::collections::{BTreeMap, BTreeSet};

use finds_domain::posting::*;

const REQUIRED: SkillRequirementLevel = SkillRequirementLevel::Required;
const PREFERRED: SkillRequirementLevel = SkillRequirementLevel::Preferred;
const MENTIONED: SkillRequirementLevel = SkillRequirementLevel::Mentioned;

fn raw(title: &str, description: &str) -> RawPosting {
    let url = PostingUrl::parse("https://jobs.example/one").unwrap();
    RawPosting::new("one".into(), title.into(), description.into(), url).unwrap()
}

fn classify(raw: &RawPosting) -> PostingClassification {
    classify_posting(raw, SkillTaxonomy::v1())
}

fn levels(description: &str) -> BTreeMap<String, SkillRequirementLevel> {
    let skills = classify(&raw("Engineer", description)).skills;
    skills.into_iter().filter_map(|skill| Some((skill.slug?, skill.level))).collect()
}

fn assert_levels(fixtures: &[(&str, &[(&str, SkillRequirementLevel)])]) {
    for (description, expected) in fixtures {
        let expected: BTreeMap<_, _> = expected.iter().map(|(slug, level)| (slug.to_string(), *level)).collect();
        assert_eq!(levels(description), expected, "{description}");
    }
}

#[test]
fn copular_requirements_are_technical_while_ordinary_verbs_are_not() {
    assert_levels(&[
        ("Requirements:\nGo is required", &[("go", REQUIRED)]),
        ("Requirements:\nReact is required", &[("react", REQUIRED)]),
        ("Preferred:\nReact is preferred", &[("react", PREFERRED)]),
        ("React required", &[("react", REQUIRED)]),
        ("자격요건\nGo는 필수입니다", &[("go", REQUIRED)]),
        ("우대사항\nReact는 우대합니다", &[("react", PREFERRED)]),
        ("Requirements:\nYou go above and beyond for customers", &[]),
        ("Requirements:\nReact to incidents quickly", &[]),
        ("Preferred:\nReact to incidents quickly", &[]),
        ("Requirements:\nGo is not required", &[("go", MENTIONED)]),
        ("자격요건\nYou go above and beyond for customers\nReact to incidents quickly", &[]),
        ("Skills:\nReact to incidents quickly and go above and beyond", &[]),
        ("Requirements:\nGo, React", &[("go", REQUIRED), ("react", REQUIRED)]),
        ("Requirements:\ngo and react experience required", &[("go", REQUIRED), ("react", REQUIRED)]),
        ("자격요건\nGo 및 React 개발 경험 필수", &[("go", REQUIRED), ("react", REQUIRED)]),
        ("Requirements:\nExperience with Go and React", &[("go", REQUIRED), ("react", REQUIRED)]),
        ("Requirements:\nReact developer and Go engineer", &[("react", REQUIRED), ("go", REQUIRED)]),
    ]);
}

#[test]
fn shared_list_suffixes_apply_to_every_member_while_independent_qualifiers_retain_scope() {
    assert_levels(&[
        ("Requirements:\nJava and Kotlin not required", &[("java", MENTIONED), ("kotlin", MENTIONED)]),
        ("Java, Kotlin required", &[("java", REQUIRED), ("kotlin", REQUIRED)]),
        ("자격요건\n자바 및 코틀린 필수는 아닙니다", &[("java", MENTIONED), ("kotlin", MENTIONED)]),
        ("자바, 코틀린 필수", &[("java", REQUIRED), ("kotlin", REQUIRED)]),
        ("Java and Kotlin preferred", &[("java", PREFERRED), ("kotlin", PREFERRED)]),
        ("Java required and Kotlin preferred", &[("java", REQUIRED), ("kotlin", PREFERRED)]),
        ("Java required, Kotlin not required", &[("java", REQUIRED), ("kotlin", MENTIONED)]),
        ("자바 필수 및 코틀린 우대", &[("java", REQUIRED), ("kotlin", PREFERRED)]),
        (
            "Java, Kotlin required; Python, Rust preferred",
            &[("java", REQUIRED), ("kotlin", REQUIRED), ("python", PREFERRED), ("rust", PREFERRED)],
        ),
        ("Requirements:\nNo Java and Kotlin experience required", &[("java", MENTIONED), ("kotlin", MENTIONED)]),
        ("Java; Kotlin required", &[("java", MENTIONED), ("kotlin", REQUIRED)]),
        ("Java not required. Kotlin required", &[("java", MENTIONED), ("kotlin", REQUIRED)]),
        ("Java not required but Kotlin required", &[("java", MENTIONED), ("kotlin", REQUIRED)]),
    ]);
}

#[test]
fn requirement_negations_precede_positive_hints() {
    assert_levels(&[
        ("Requirements:\nNo Java experience required", &[("java", MENTIONED)]),
        ("Requirements:\nKotlin 필수는 아닙니다", &[("kotlin", MENTIONED)]),
        ("Requirements:\nJava experience is not required", &[("java", MENTIONED)]),
        ("자격요건\n코틀린 필수가 아닙니다", &[("kotlin", MENTIONED)]),
        ("자격요건\n코틀린 필수 아님", &[("kotlin", MENTIONED)]),
        ("No Java experience required; Kotlin required", &[("java", MENTIONED), ("kotlin", REQUIRED)]),
        ("Java experience required", &[("java", REQUIRED)]),
        ("코틀린 필수입니다", &[("kotlin", REQUIRED)]),
    ]);
}

#[test]
fn sections_and_inline_hints_classify_requirement_levels() {
    let sections: &[_] = &[("kotlin", REQUIRED), ("java", REQUIRED), ("python", PREFERRED), ("react", MENTIONED)];
    assert_levels(&[
        ("자격요건\n코틀린, Java\n우대사항\n파이썬\n담당업무\nReact", sections),
        ("Requirements:\nKotlin, Java\nNice to have:\nPython\nResponsibilities:\nReact", sections),
        (
            "Java required\nKotlin preferred\nPython 필수\nReact 우대\nRedis",
            &[
                ("java", REQUIRED),
                ("kotlin", PREFERRED),
                ("python", REQUIRED),
                ("react", PREFERRED),
                ("redis", MENTIONED),
            ],
        ),
        (
            "## Requirements: Java\n**Preferred**\nKotlin\nTech stack: Redis",
            &[("java", REQUIRED), ("kotlin", PREFERRED), ("redis", MENTIONED)],
        ),
    ]);
}

#[test]
fn aliases_collapse_to_strongest_evidence_and_unknown_candidates_are_retained() {
    let result = classify(&raw("Engineer", "Skills:\nFutureDB, 코틀린\nPreferred:\nKotlin\nRequired:\nKOTLIN"));
    let kotlin: Vec<_> = result.skills.iter().filter(|skill| skill.slug.as_deref() == Some("kotlin")).collect();
    assert_eq!(kotlin.len(), 1);
    assert_eq!((kotlin[0].level, kotlin[0].text.as_str()), (REQUIRED, "KOTLIN"));
    assert!(result.skills.iter().any(|skill| skill.slug.is_none() && skill.text == "FutureDB"));

    let joined =
        classify(&raw("Engineer", "Skills:\nKotlin and FutureDB / OtherDB\nRequirements:\nJava is not required"));
    let unknown: Vec<_> = joined.skills.iter().filter(|skill| skill.slug.is_none()).map(|skill| &skill.text).collect();
    assert_eq!(unknown, ["FutureDB", "OtherDB"]);
}

#[test]
fn token_boundaries_avoid_language_collisions_and_natural_language_go() {
    let cases: &[(&str, &[&str])] = &[
        ("C++ C# .NET", &["cpp", "csharp", "dotnet"]),
        ("C/C++/C#", &["c", "cpp", "csharp"]),
        ("JavaScript GraphQL Django cargo GitHub Springfield reactively", &["javascript", "graphql", "django"]),
        ("We go to market and let customers react to changes", &[]),
        ("Go developer, Golang and React developer", &["go", "react"]),
        ("Go-to-market and ongoing work", &[]),
        ("Go to market with us. Go ahead and apply.", &[]),
        ("코틀린과 자바를 사용합니다", &["kotlin", "java"]),
        ("Kotlin과 Java를 사용합니다. C++. Node.js. .NET.", &["kotlin", "java", "cpp", "nodejs", "dotnet"]),
    ];
    for (description, expected) in cases {
        let expected: BTreeSet<_> = expected.iter().map(|slug| slug.to_string()).collect();
        assert_eq!(levels(description).into_keys().collect::<BTreeSet<_>>(), expected, "{description}");
    }
}

#[test]
fn hints_normalize_and_unknown_hints_are_preserved() {
    let with = |employment: Option<&str>, remote: Option<&str>, location: Option<&str>| {
        let mut posting = raw("Engineer", "Full-time remote backend opportunities");
        posting.employment_hint = employment.map(str::to_owned);
        posting.remote_hint = remote.map(str::to_owned);
        posting.location_hint = location.map(str::to_owned);
        classify(&posting)
    };
    for (hint, expected) in [
        ("FULL_TIME", EmploymentType::FullTime),
        ("full_time", EmploymentType::FullTime),
        ("정규직", EmploymentType::FullTime),
        ("full-time", EmploymentType::FullTime),
        ("CONTRACT", EmploymentType::Contract),
        ("계약직", EmploymentType::Contract),
        ("internship", EmploymentType::Internship),
        ("파트타임", EmploymentType::PartTime),
    ] {
        assert_eq!(with(Some(hint), None, None).employment.value, expected, "{hint}");
    }
    for (hint, expected) in [
        ("remote", RemotePolicy::Remote),
        ("재택근무", RemotePolicy::Remote),
        ("hybrid", RemotePolicy::Hybrid),
        ("출근", RemotePolicy::Onsite),
        ("remote or onsite", RemotePolicy::Unknown),
    ] {
        assert_eq!(with(None, Some(hint), None).remote.value, expected, "{hint}");
    }
    let unknown = with(Some("Seasonal special"), Some("Negotiable"), Some("  Moon   Base  "));
    assert_eq!(unknown.employment.value, EmploymentType::Unknown);
    assert_eq!(unknown.employment.raw_value.as_deref(), Some("Seasonal special"));
    assert_eq!(unknown.remote.raw_value.as_deref(), Some("Negotiable"));
    let location = unknown.location.unwrap();
    assert_eq!((location.display_name.as_str(), location.search_value.as_str()), ("Moon Base", "moon base"));
    for hint in ["서울특별시", "Seoul"] {
        assert_eq!(with(None, None, Some(hint)).location.unwrap().search_value, "seoul");
    }
    let absent = with(None, None, None);
    assert_eq!(absent.location, None);
    assert_eq!(absent.employment.value, EmploymentType::Unknown);
    assert_eq!(absent.remote.value, RemotePolicy::Unknown);
}

#[test]
fn roles_come_from_the_title_only() {
    for (title, expected) in [
        ("백엔드 개발자", RoleCategory::Backend),
        ("Frontend Engineer", RoleCategory::Frontend),
        ("Full-stack Developer", RoleCategory::Fullstack),
        ("iOS Engineer", RoleCategory::Mobile),
        ("Data Engineer", RoleCategory::Data),
        ("DevOps Engineer", RoleCategory::Devops),
        ("Product Designer", RoleCategory::Design),
        ("Product Manager", RoleCategory::Product),
        ("QA Engineer", RoleCategory::Qa),
        ("Mystery specialist", RoleCategory::Unknown),
        ("Backend and Frontend Engineer", RoleCategory::Unknown),
    ] {
        let role = classify(&raw(title, "backend")).role;
        assert_eq!(role.value, expected, "{title}");
        assert_eq!(role.raw_value.as_deref(), Some(title));
    }
}
