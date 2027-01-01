import RelayRuntime, { type Environment } from "relay-runtime";
import { companiesQuery, skillsQuery } from "../../relay/DiscoveryOperations";
import type { DiscoveryOperationsSkillsQuery } from "../../__generated__/DiscoveryOperationsSkillsQuery.graphql";
import type { DiscoveryOperationsCompaniesQuery } from "../../__generated__/DiscoveryOperationsCompaniesQuery.graphql";
import type { ComboboxOption } from "../../ui/Combobox";

const PAGE_SIZE = 100;

export async function searchSkills(environment: Environment, query: string): Promise<ComboboxOption[]> {
  const data = await RelayRuntime.fetchQuery<DiscoveryOperationsSkillsQuery>(environment, skillsQuery, { query: query.trim() || null, first: PAGE_SIZE }).toPromise();
  if (!data || data.skills.error) throw new Error("Skill search failed");
  return data.skills.edges.map(({ node }) => ({ value: node.slug, label: node.displayName }));
}

export async function loadCompanies(environment: Environment): Promise<ComboboxOption[]> {
  const companies = new Map<string, string>();
  let after: string | null | undefined;
  do {
    const data = await RelayRuntime.fetchQuery<DiscoveryOperationsCompaniesQuery>(environment, companiesQuery, { first: PAGE_SIZE, after }).toPromise();
    if (!data || data.careerSites.error) throw new Error("Company list failed");
    for (const { node } of data.careerSites.edges) companies.set(node.id, node.displayName);
    const next = data.careerSites.pageInfo.hasNextPage ? data.careerSites.pageInfo.endCursor : undefined;
    if (next && next === after) throw new Error("Company list repeated a page");
    after = next;
  } while (after);
  return [...companies].map(([value, label]) => ({ value, label })).sort((a, b) => a.label.localeCompare(b.label, "ko"));
}
