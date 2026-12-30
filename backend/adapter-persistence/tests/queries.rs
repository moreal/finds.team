//! What the public search returns, compared with the domain's own definition of each filter.

mod support;

use std::collections::BTreeSet;

use finds_application::connection::{ConnectionError, ConnectionPage, ConnectionRequest, Cursor};
use finds_application::ports::{DiscoveryQueries, SiteInsertion};
use finds_domain::posting::*;
use finds_domain::search::{CanonicalSkill, Filter, LocationKey, TextQuery};
use rand::rngs::StdRng;
use rand::seq::IndexedRandom;
use rand::{Rng, SeedableRng};
use support::*;

const SKILLS: [&str; 3] = ["java", "kotlin", "typescript"];

fn page(first: i32, after: Option<&Cursor>) -> ConnectionRequest {
    ConnectionRequest::new(Some(first), after.map(|cursor| cursor.0.clone())).unwrap()
}

fn skill(slug: &str) -> CanonicalSkill {
    CanonicalSkill::new(slug).unwrap()
}

fn ids(page: &ConnectionPage<JobPosting>) -> Vec<i64> {
    page.edges.iter().map(|edge| edge.node.id.value()).collect()
}

struct Row<'a> {
    site: i64,
    title: &'a str,
    status: &'a str,
    /// Seconds after [`now`].
    updated: u64,
    classified: bool,
    skills: &'a [(&'a str, &'a str)],
}

const OPEN: Row<'static> =
    Row { site: 1, title: "Engineer", status: "OPEN", updated: 0, classified: true, skills: &[] };

impl Database {
    async fn posting(&self, row: Row<'_>) -> i64 {
        self.classified_posting(row, "BACKEND", "FULL_TIME", "REMOTE", "seoul").await
    }

    async fn classified_posting(&self, row: Row<'_>, role: &str, employment: &str, remote: &str, place: &str) -> i64 {
        let Row { site, title, status, updated, classified, skills } = row;
        let key = self.count("job_postings").await;
        let title = title.replace('\'', "''");
        let closed_at = if status == "OPEN" { "NULL".to_owned() } else { format!("'{}'", after(updated)) };
        let classification = if classified {
            format!("1, '{role}', '{employment}', '{remote}', '{place}', '{place}'")
        } else {
            "NULL, NULL, NULL, NULL, NULL, NULL".to_owned()
        };
        let id = self
            .scalar(format!(
                "INSERT INTO job_postings (career_site_id, external_key, title, description_text, canonical_url,
                   content_hash, status, first_seen_at, last_seen_at, updated_at, closed_at,
                   taxonomy_version, role_category, employment_type, remote_policy,
                   location_display_name, location_search_value)
                 VALUES ({site}, 'k{key}', '{title}', 'Description', 'https://jobs.example.test/{key}',
                   repeat('0', 64), '{status}', '{}', '{}', '{}', {closed_at}, {classification}) RETURNING id",
                now(),
                after(updated),
                after(updated),
            ))
            .await;
        for (order, (skill, level)) in skills.iter().enumerate() {
            self.execute(format!(
                "INSERT INTO posting_skills
                   (job_posting_id, skill, requirement_level, canonical_slug, mention_text, mention_order)
                 VALUES ({id}, '{skill}', '{level}', '{skill}', '{skill}', {order})"
            ))
            .await;
        }
        id
    }

    async fn search(&self, filter: &Filter, request: ConnectionRequest) -> ConnectionPage<JobPosting> {
        self.store.posting_pages(&[(filter.clone(), request)]).await.unwrap().remove(0).unwrap()
    }
}

fn random_filter(random: &mut StdRng, depth: u32) -> Filter {
    let leaf = |random: &mut StdRng| match random.random_range(0..9) {
        0 => Filter::AtSite(site_id(random.random_range(1..=2))),
        1 => Filter::TextContains(
            TextQuery::new(*["engineer", "KOTLIN", "%", "_", "역"].choose(random).unwrap()).unwrap(),
        ),
        2 => Filter::HasStatus(*[PostingStatus::Open, PostingStatus::Closed].choose(random).unwrap()),
        3 => Filter::UpdatedAfter(after(random.random_range(0..5))),
        4 => Filter::HasSkill {
            skill: skill(SKILLS.choose(random).unwrap()),
            level: *[None, Some(SkillRequirementLevel::Required), Some(SkillRequirementLevel::Preferred)]
                .choose(random)
                .unwrap(),
        },
        5 => Filter::HasRole(*[RoleCategory::Backend, RoleCategory::Unknown].choose(random).unwrap()),
        6 => Filter::HasEmployment(*[EmploymentType::FullTime, EmploymentType::Contract].choose(random).unwrap()),
        7 => Filter::HasRemotePolicy(*[RemotePolicy::Remote, RemotePolicy::Onsite].choose(random).unwrap()),
        _ => Filter::AtLocation(LocationKey::new(*["seoul", "busan"].choose(random).unwrap()).unwrap()),
    };
    if depth == 0 {
        return leaf(random);
    }
    let group = |random: &mut StdRng| {
        let size = random.random_range(0..4);
        (0..size).map(|_| random_filter(random, depth - 1)).collect()
    };
    match random.random_range(0..5) {
        0 => Filter::Not(Box::new(random_filter(random, depth - 1))),
        1 => Filter::And(group(random)),
        2 => Filter::Or(group(random)),
        _ => leaf(random),
    }
}

#[tokio::test]
async fn every_filter_selects_exactly_what_the_domain_says_it_matches() {
    let database = Database::new().await;
    database.site("one.example.test", "One").await;
    database.site("two.example.test", "Two").await;
    let mut random = StdRng::seed_from_u64(20260923);
    for _ in 0..60 {
        let levels = ["REQUIRED", "PREFERRED", "MENTIONED"];
        let classified = random.random_bool(0.8);
        let skills: Vec<_> = SKILLS
            .into_iter()
            .filter_map(|skill| random.random_bool(0.4).then(|| (skill, *levels.choose(&mut random).unwrap())))
            .collect();
        let row = Row {
            site: random.random_range(1..=2),
            title: ["Engineer", "Kotlin 100%", "snake_case", "백엔드 역할", "Designer"].choose(&mut random).unwrap(),
            status: ["OPEN", "CLOSED"].choose(&mut random).unwrap(),
            updated: random.random_range(0..5),
            classified,
            skills: if classified { &skills } else { &[] },
        };
        let role = *["BACKEND", "UNKNOWN", "DATA"].choose(&mut random).unwrap();
        let employment = *["FULL_TIME", "CONTRACT"].choose(&mut random).unwrap();
        let remote = *["REMOTE", "ONSITE"].choose(&mut random).unwrap();
        let place = *["seoul", "busan"].choose(&mut random).unwrap();
        database.classified_posting(row, role, employment, remote, place).await;
    }
    let everything = database.search(&Filter::And(Vec::new()), page(100, None)).await;
    assert_eq!((everything.edges.len(), everything.total_count), (60, 60));

    let mut distinct = BTreeSet::new();
    for _ in 0..300 {
        let filter = random_filter(&mut random, 3);
        let expected: Vec<i64> = everything
            .edges
            .iter()
            .filter(|edge| filter.matches(&edge.node))
            .map(|edge| edge.node.id.value())
            .collect();
        let found = database.search(&filter, page(100, None)).await;
        assert_eq!(ids(&found), expected, "{filter:?}");
        assert_eq!(found.total_count, expected.len() as i64);
        distinct.insert(expected);
    }
    assert!(distinct.len() > 30, "the filters were too uniform to prove anything");
}

#[tokio::test]
async fn text_search_is_literal_and_case_insensitive() {
    let database = Database::new().await;
    database.site("one.example.test", "One").await;
    let mut titles = Vec::new();
    for title in ["100% Remote", "snake_case", "back\\slash", "O'Reilly"] {
        titles.push(database.posting(Row { title, ..OPEN }).await);
    }
    for (text, index) in [("0% r", 0), ("e_c", 1), ("\\S", 2), ("o'r", 3)] {
        let filter = Filter::TextContains(TextQuery::new(text).unwrap());
        assert_eq!(ids(&database.search(&filter, page(10, None)).await), [titles[index]], "{text}");
    }
}

#[tokio::test]
async fn pages_stay_stable_across_ties_and_newer_postings() {
    let database = Database::new().await;
    database.site("one.example.test", "One").await;
    let mut expected = Vec::new();
    for updated in [1, 1, 3, 3, 3] {
        expected.push(database.posting(Row { updated, ..OPEN }).await);
    }
    expected.reverse();
    let everything = Filter::And(Vec::new());

    let first = database.search(&everything, page(2, None)).await;
    assert!(first.has_next_page && !first.has_previous_page);
    database.posting(Row { updated: 9, ..OPEN }).await;
    let second = database.search(&everything, page(2, Some(&first.edges[1].cursor))).await;
    assert!(second.has_next_page && second.has_previous_page);
    let third = database.search(&everything, page(2, Some(&second.edges[1].cursor))).await;
    assert!(!third.has_next_page);
    assert_eq!([ids(&first), ids(&second), ids(&third)].concat(), expected);
    let beyond = database.search(&everything, page(2, Some(&third.edges[0].cursor))).await;
    assert_eq!((beyond.edges.len(), beyond.total_count), (0, 6));

    database.execute(format!("DELETE FROM job_postings WHERE id = {}", expected[1])).await;
    let resumed = database.search(&everything, page(2, Some(&first.edges[1].cursor))).await;
    assert_eq!(ids(&resumed), ids(&second), "a cursor outlives its posting");
}

#[tokio::test]
async fn cursors_belong_to_one_filter_and_invalid_ones_fail_alone() {
    let database = Database::new().await;
    database.site("one.example.test", "One").await;
    for _ in 0..3 {
        database.posting(Row { skills: &[("java", "REQUIRED")], ..OPEN }).await;
    }
    let open = Filter::HasStatus(PostingStatus::Open);
    let java = Filter::HasSkill { skill: skill("java"), level: None };
    let both = Filter::And(vec![open.clone(), java.clone()]);
    let reordered = Filter::And(vec![java.clone(), open.clone()]);
    let cursor = database.search(&both, page(1, None)).await.edges[0].cursor.clone();
    assert_eq!(database.search(&reordered, page(1, Some(&cursor))).await.edges.len(), 1);

    let results = database
        .store
        .posting_pages(&[
            (open.clone(), page(1, None)),
            (open.clone(), page(1, Some(&cursor))),
            (java, page(1, Some(&Cursor("not-a-cursor".into())))),
            (both, page(1, Some(&cursor))),
        ])
        .await
        .unwrap();
    let outcomes: Vec<_> = results.into_iter().map(|result| result.map(|page| page.edges.len())).collect();
    let invalid = Err(ConnectionError::InvalidCursor);
    assert_eq!(outcomes, [Ok(1), invalid, invalid, Ok(1)]);
    assert!(matches!(database.store.career_sites(&page(1, Some(&cursor))).await, Ok(Err(_))));
}

#[tokio::test]
async fn skill_pages_count_open_classified_postings_once() {
    let database = Database::new().await;
    for (host, name) in [("one", "One"), ("two", "Two"), ("three", "Three"), ("four", "Four")] {
        database.site(&format!("{host}.example.test"), name).await;
    }
    let java_and = |site, status, other| Row { site, status, skills: other, ..OPEN };
    database.posting(java_and(1, "OPEN", &[("java", "REQUIRED"), ("kotlin", "PREFERRED")])).await;
    database.posting(java_and(1, "OPEN", &[("java", "PREFERRED"), ("kotlin", "REQUIRED")])).await;
    database.posting(java_and(2, "CLOSED", &[("java", "REQUIRED"), ("typescript", "REQUIRED")])).await;
    database.posting(java_and(3, "OPEN", &[("java", "MENTIONED")])).await;
    database.posting(java_and(4, "OPEN", &[("kotlin", "REQUIRED")])).await;
    let java = skill("java");

    let first = database.store.skill_companies(&[(java, page(1, None))]).await.unwrap().remove(0).unwrap();
    assert_eq!((first.edges[0].node.id, first.total_count, first.has_next_page), (site_id(1), 2, true));
    let second = database.store.skill_companies(&[(java, page(5, Some(&first.edges[0].cursor)))]).await.unwrap();
    let second: Vec<_> = second[0].as_ref().unwrap().edges.iter().map(|edge| edge.node.id).collect();
    assert_eq!(second, [site_id(3)]);

    let related = database.store.related_skills(&[(java, page(5, None))]).await.unwrap().remove(0).unwrap();
    assert_eq!(related.edges.iter().map(|edge| edge.node.slug()).collect::<Vec<_>>(), ["kotlin"]);
    let counts = database.store.requirement_counts(&[skill("typescript"), java]).await.unwrap();
    assert_eq!([counts[0].required, counts[1].required, counts[1].preferred, counts[1].mentioned], [0, 1, 1, 1]);
}

#[tokio::test]
async fn the_skill_catalog_is_searched_by_alias_and_paged_by_slug() {
    let database = Database::new().await;
    let all = SkillTaxonomy::v1().skills().len() as i64;
    let mut slugs = Vec::new();
    let mut cursor = None;
    loop {
        let found = database.store.skills(None, &page(7, cursor.as_ref())).await.unwrap().unwrap();
        assert_eq!(found.total_count, all);
        slugs.extend(found.edges.iter().map(|edge| edge.node.slug().to_owned()));
        cursor = found.edges.last().map(|edge| edge.cursor.clone());
        if !found.has_next_page {
            break;
        }
    }
    assert!(slugs.is_sorted() && slugs.len() as i64 == all);
    let found = database.store.skills(Some(" TypeS "), &page(5, None)).await.unwrap().unwrap();
    assert_eq!(found.edges.iter().map(|edge| edge.node.slug()).collect::<Vec<_>>(), ["typescript"]);
}

#[tokio::test]
async fn slugs_are_unique_and_lookups_keep_the_requested_order() {
    let database = Database::new().await;
    let first = database.site("one.example.test", "Same Name").await;
    let second = database.site("two.example.test", "Same Name").await;
    assert_ne!(first.slug, second.slug);
    assert_eq!(database.store.site_by_slug(second.slug.as_deref().unwrap()).await.unwrap().unwrap().id, second.id);
    assert_eq!(database.store.site_by_slug("missing").await.unwrap(), None);
    let mut tx = database.begin().await;
    let again = tx.insert_site(&new_site("one.example.test", "Renamed")).await.unwrap();
    assert!(!matches!(again, SiteInsertion::Inserted(_)));
    drop(tx);

    let wanted = [second.id, site_id(99), first.id, second.id];
    let found = database.store.sites_by_id(&wanted).await.unwrap();
    let found: Vec<_> = found.into_iter().map(|site| site.map(|site| site.id)).collect();
    assert_eq!(found, [Some(second.id), None, Some(first.id), Some(second.id)]);
}
