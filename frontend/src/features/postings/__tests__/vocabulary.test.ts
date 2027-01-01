import { expect, it } from "vitest";
import { parseJobSearch } from "../filterCodec";
import { describeConstraint, knownLabel, skillConditions } from "../vocabulary";

const names = { skills: new Map([["kotlin", "Kotlin"]]), company: "당근" };

it.each([
  ["role", "backend", "직무: 백엔드"],
  ["employment", "full-time", "고용 형태: 정규직"],
  ["site", "site-1", "회사: 당근"],
  ["skill", "kotlin:required", "기술: Kotlin (필수)"],
  ["skill", "-kotlin:preferred", "기술: Kotlin (우대 제외)"],
  ["skill", "-java", "기술: java (제외)"],
  ["q", "플랫폼", "검색어: 플랫폼"],
])("describes the %s=%s constraint in words", (key, value, description) => {
  expect(describeConstraint(key, value, names)).toBe(description);
});

it("leaves out classifications that tell a reader nothing", () => {
  expect(knownLabel("employment", "FULL_TIME")).toBe("정규직");
  expect(knownLabel("remote", "UNKNOWN")).toBeUndefined();
  expect(knownLabel("remote", undefined)).toBeUndefined();
});

it.each(["kotlin", "-kotlin:preferred"])("offers only conditions the jobs URL accepts for %s, including the current one", encoded => {
  const conditions = skillConditions(encoded).map(option => option.value);
  expect(conditions).toContain(encoded);
  for (const value of conditions) expect(parseJobSearch(new URLSearchParams({ skill: value }).toString()).corrections).toEqual([]);
});
