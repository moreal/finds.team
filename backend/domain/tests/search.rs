use finds_domain::career::CareerSiteId;
use finds_domain::posting::*;
use finds_domain::search::*;
use finds_domain::time::Instant;
use rand::rngs::StdRng;
use rand::seq::IndexedRandom;
use rand::{Rng, SeedableRng};

fn posting(site: i64, title: &str, description: &str, updated_at: Instant, closed: bool) -> JobPosting {
    let url = PostingUrl::parse("https://jobs.example/postings/one").unwrap();
    let raw = RawPosting::new("one".into(), title.into(), description.into(), url).unwrap();
    enrich(raw, site, updated_at, closed, false)
}

fn enrich(raw: RawPosting, site: i64, updated_at: Instant, closed: bool, classified: bool) -> JobPosting {
    let hash = raw.content_hash();
    let classification = classified.then(|| classify_posting(&raw, SkillTaxonomy::v1()));
    let times = PostingTimes {
        first_seen_at: updated_at,
        last_seen_at: updated_at,
        updated_at,
        closed_at: closed.then_some(updated_at),
    };
    JobPosting::new(
        JobPostingId::new(1).unwrap(),
        CareerSiteId::new(site).unwrap(),
        raw,
        hash,
        0,
        times,
        classification,
    )
    .unwrap()
}

fn text(value: &str) -> Filter {
    Filter::TextContains(TextQuery::new(value).unwrap())
}

fn skill(slug: &str, level: Option<SkillRequirementLevel>) -> Filter {
    Filter::HasSkill { skill: CanonicalSkill::new(slug).unwrap(), level }
}

fn now() -> Instant {
    "2026-09-22T00:00:00Z".parse().unwrap()
}

#[test]
fn boolean_groups_have_algebraic_identities_and_normalize() {
    let sample = posting(1, "Backend Engineer", "Build APIs", now(), false);
    assert!(Filter::And(vec![]).matches(&sample));
    assert!(!Filter::Or(vec![]).matches(&sample));
    let (leaf, open) = (text("kotlin"), Filter::HasStatus(PostingStatus::Open));
    let negate = |filter: Filter| Filter::Not(Box::new(filter));
    assert_eq!(negate(negate(leaf.clone())).normalize(), leaf);
    assert_eq!(
        Filter::And(vec![Filter::And(vec![leaf.clone()]), open.clone()]).normalize(),
        Filter::And(vec![leaf.clone(), open.clone()])
    );
    assert_eq!(
        Filter::Or(vec![leaf.clone(), Filter::Or(vec![open.clone(), leaf.clone()])]).normalize(),
        Filter::Or(vec![leaf, open])
    );
}

#[test]
fn normalization_preserves_match_semantics() {
    let mut random = StdRng::seed_from_u64(20_260_922);
    for _ in 0..1000 {
        let filter = generated_filter(&mut random, 4);
        let candidate = generated_posting(&mut random);
        assert_eq!(filter.matches(&candidate), filter.clone().normalize().matches(&candidate), "{filter:?}");
    }
}

#[test]
fn leaf_filters_match_observable_posting_values() {
    let sample = posting(2, "KOTLIN Backend", "Remote-friendly APIs", now(), false);
    let at_site = Filter::AtSite(CareerSiteId::new(2).unwrap());
    for filter in [
        at_site.clone(),
        text("kotlin"),
        text("REMOTE"),
        Filter::HasStatus(PostingStatus::Open),
        Filter::UpdatedAfter("2026-09-21T23:59:59Z".parse().unwrap()),
    ] {
        assert!(filter.matches(&sample), "{filter:?}");
    }
    assert!(!Filter::UpdatedAfter(now()).matches(&sample));
    assert!(!Filter::Not(Box::new(at_site)).matches(&sample));
}

#[test]
fn text_and_location_values_reject_blank_and_nul_but_keep_unicode() {
    for value in [" ", "x\0y"] {
        assert!(TextQuery::new(value).is_err());
        assert!(LocationKey::new(value).is_err());
    }
    for value in ["서울", "Zürich", "e\u{301}", "👩‍💻", "\t Kotlin\r\n", "x\u{1}y", "x\u{85}y\u{2028}"] {
        assert!(text(value).matches(&posting(1, value, "", now(), false)), "{value:?}");
        assert_eq!(LocationKey::new(value).unwrap().as_str(), value);
    }
}

#[test]
fn enrichment_leaves_match_canonical_values_with_exact_requirement_level() {
    let base = posting(1, "Backend Engineer", "Required:\nKotlin\nPreferred:\nJava", now(), false);
    let mut raw = base.raw.clone();
    raw.employment_hint = Some("정규직".into());
    raw.remote_hint = Some("hybrid".into());
    raw.location_hint = Some("서울".into());
    let enriched = enrich(raw, 1, now(), false, true);
    let at = |key| Filter::AtLocation(LocationKey::new(key).unwrap());
    for filter in [
        skill("kotlin", Some(SkillRequirementLevel::Required)),
        skill("kotlin", None),
        Filter::HasRole(RoleCategory::Backend),
        Filter::HasEmployment(EmploymentType::FullTime),
        Filter::HasRemotePolicy(RemotePolicy::Hybrid),
        at("seoul"),
    ] {
        assert!(filter.matches(&enriched), "{filter:?}");
        assert!(!filter.matches(&base), "{filter:?}");
    }
    assert!(!skill("kotlin", Some(SkillRequirementLevel::Preferred)).matches(&enriched));
    assert!(!at("busan").matches(&enriched));
    for slug in ["futuredb", "코틀린"] {
        assert!(CanonicalSkill::new(slug).is_err());
    }
}

fn generated_filter(random: &mut StdRng, depth: u32) -> Filter {
    if depth == 0 {
        return match random.random_range(0..9) {
            0 => Filter::AtSite(CareerSiteId::new(random.random_range(1..4)).unwrap()),
            1 => text(["kotlin", "java", "remote"].choose(random).unwrap()),
            2 => Filter::HasStatus(*PostingStatus::ALL.choose(random).unwrap()),
            3 => Filter::UpdatedAfter(Instant::from_epoch_seconds(random.random_range(0..2_000_000_000))),
            4 => skill(
                ["kotlin", "java", "python"].choose(random).unwrap(),
                Some(*SkillRequirementLevel::ALL.choose(random).unwrap()),
            ),
            5 => Filter::HasRole(*RoleCategory::ALL.choose(random).unwrap()),
            6 => Filter::HasEmployment(*EmploymentType::ALL.choose(random).unwrap()),
            7 => Filter::HasRemotePolicy(*RemotePolicy::ALL.choose(random).unwrap()),
            _ => Filter::AtLocation(LocationKey::new(*["seoul", "busan", "moon"].choose(random).unwrap()).unwrap()),
        };
    }
    let group = random.random_range(0..3);
    let mut children = || {
        let count = random.random_range(0..4);
        (0..count).map(|_| generated_filter(random, depth - 1)).collect()
    };
    match group {
        0 => Filter::And(children()),
        1 => Filter::Or(children()),
        _ => Filter::Not(Box::new(generated_filter(random, depth - 1))),
    }
}

fn generated_posting(random: &mut StdRng) -> JobPosting {
    let title = *["Kotlin backend", "Java platform", "Remote data"].choose(random).unwrap();
    let description = *["Required:\nKotlin", "Preferred:\nJava", "Python"].choose(random).unwrap();
    let seen = Instant::from_epoch_seconds(random.random_range(0..2_000_000_000));
    let mut raw = posting(1, title, description, seen, false).raw;
    let mut hint = |values: &[&str]| random.random_bool(0.75).then(|| values.choose(random).unwrap().to_string());
    raw.employment_hint = hint(&["정규직", "CONTRACT"]);
    raw.remote_hint = hint(&["remote", "hybrid", "onsite"]);
    raw.location_hint = hint(&["서울", "Busan", "Unknown place"]);
    enrich(raw, random.random_range(1..4), seen, random.random_bool(0.5), true)
}
