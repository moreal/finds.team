import { renderToString } from "@solidjs/web";
import { JSDOM } from "jsdom";
import { expect, it } from "vitest";
import { FilterBuilder, jobSearchFromForm } from "../FilterBuilder";

it("renders shareable filters as a labeled GET form with skill exclusion and level preserved", () => {
  const names = { skills: new Map([["java", "Java"]]), company: "당근" };
  const html = renderToString(() => <FilterBuilder names={names} searchSkills={async () => []} loadCompanies={async () => []}
    state={{ text: "Kotlin", skills: [{ slug: "java", level: "PREFERRED", exclude: true }], remote: "REMOTE", siteId: "site-1" }} />, { manifest: {} });
  const document = new JSDOM(html).window.document;
  const form = document.querySelector("form")!;
  expect(form.method).toBe("get");
  expect(form.getAttribute("action")).toBe("/jobs");
  expect(Object.fromEntries(new document.defaultView!.FormData(form))).toMatchObject({ q: "Kotlin", remote: "remote", site: "site-1" });
  expect(new document.defaultView!.FormData(form).getAll("skill")).toContain("-java:preferred");
  expect(document.querySelector<HTMLSelectElement>('select[name="skill"]')?.labels[0].textContent).toBe("Java 조건");
  for (const control of form.querySelectorAll('input:not([type="hidden"]), select')) {
    expect(document.querySelector(`label[for="${control.id}"]`)).not.toBeNull();
  }
});

it("submitting controls removes empty values and keeps repeated skills", () => {
  const data = new FormData();
  data.set("q", "  platform  ");
  data.set("remote", "");
  data.append("skill", "kotlin:required");
  data.append("skill", "-java");
  expect(jobSearchFromForm(data).canonicalSearch).toBe("?q=platform&skill=kotlin%3Arequired&skill=-java");
});

it("keeps invalid skill corrections alongside the canonical form destination", () => {
  const data = new FormData();
  data.set("skill", "kotlin:invalid");
  expect(jobSearchFromForm(data)).toMatchObject({ canonicalSearch: "", corrections: ["올바르지 않은 기술 조건을 지웠어요."] });
});
