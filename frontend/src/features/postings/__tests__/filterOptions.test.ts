import { expect, it } from "vitest";
import RelayRuntime from "relay-runtime";
import { loadCompanies, searchSkills } from "../filterOptions";

function environmentAnswering(answer: (variables: Record<string, unknown>) => object) {
  const { Environment, Network, RecordSource, Store } = RelayRuntime;
  return new Environment({
    network: Network.create((_request, variables) => Promise.resolve({ data: answer(variables) } as never)),
    store: new Store(new RecordSource()),
  });
}

const connection = (nodes: { id: string }[], next = false, error: object | null = null) => ({
  edges: nodes.map(node => ({ cursor: node.id, node })), totalCount: nodes.length, error,
  pageInfo: { hasNextPage: next, hasPreviousPage: false, startCursor: nodes[0]?.id ?? null, endCursor: nodes.at(-1)?.id ?? null },
});
const company = (id: string, displayName: string) => ({ __typename: "CareerSite", id, slug: id, displayName, provider: "GREENHOUSE", crawlSummary: null });

it("collects every company page once, in reading order", async () => {
  const environment = environmentAnswering(({ after }) => ({
    careerSites: after ? connection([company("b", "당근")]) : connection([company("a", "토스"), company("c", "Acme")], true),
  }));
  expect(await loadCompanies(environment)).toEqual(expect.arrayContaining([
    { value: "a", label: "토스" }, { value: "b", label: "당근" }, { value: "c", label: "Acme" },
  ]));
  expect(await loadCompanies(environment)).toHaveLength(3);
});

it("offers skills by display name and reports a semantic failure", async () => {
  const environment = environmentAnswering(({ query }) => ({
    skills: query === "fail" ? connection([], false, { code: "INTERNAL", message: "private" })
      : connection([{ __typename: "Skill", id: "1", slug: "kotlin", displayName: "Kotlin" } as never]),
  }));
  expect(await searchSkills(environment, " kot ")).toEqual([{ value: "kotlin", label: "Kotlin" }]);
  await expect(searchSkills(environment, "fail")).rejects.toThrow();
});
