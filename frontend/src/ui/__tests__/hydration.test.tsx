import { resolve } from "node:path";
import { runInContext } from "node:vm";
import { JSDOM, VirtualConsole } from "jsdom";
import { afterAll, beforeAll, expect, it, vi } from "vitest";
import { buildHydrationFixture } from "../../test/hydrationFixture";

let html: string;
let browser: JSDOM;
let document: Document;
let served: Element[];
const messages: unknown[] = [];

const button = (name: string) => [...document.querySelectorAll<HTMLButtonElement>("button")].find(element => (element.getAttribute("aria-label") ?? element.textContent) === name)!;
const field = (label: string) => [...document.querySelectorAll("label")].find(element => element.textContent === label)!.control as HTMLInputElement;
const overlay = (title: string) => [...document.querySelectorAll('[role="dialog"]')].find(element => element.textContent?.includes(title));
const shownOptions = () => [...document.querySelectorAll<HTMLElement>('[role="option"]:not([hidden])')];

function press(element: HTMLElement) {
  element.focus();
  for (const type of ["pointerdown", "mousedown", "pointerup", "mouseup"]) {
    element.dispatchEvent(new browser.window.MouseEvent(type, { bubbles: true, cancelable: true, button: 0 }));
  }
  element.click();
}

function type(element: HTMLInputElement, text: string) {
  element.focus();
  element.value = text;
  element.dispatchEvent(new browser.window.InputEvent("input", { bubbles: true, data: text, inputType: "insertText" }));
}

beforeAll(async () => {
  const [server, client] = await Promise.all([
    buildHydrationFixture(resolve(import.meta.dirname, "hydrate-server.tsx"), { server: true }),
    buildHydrationFixture(resolve(import.meta.dirname, "hydrate-client.tsx"), { globalName: "UiHydrationFixture" }),
  ]);
  html = (await import(/* @vite-ignore */ `data:text/javascript;base64,${Buffer.from(server).toString("base64")}`)).renderProbe();
  browser = new JSDOM(`<!doctype html>${html}`, {
    url: "https://finds.team/", runScripts: "outside-only", pretendToBeVisual: true,
    virtualConsole: new VirtualConsole().on("error", message => messages.push(message)).on("warn", message => messages.push(message)).on("jsdomError", message => messages.push(message)),
  });
  document = browser.window.document;
  Object.assign(browser.window, {
    CSS: { supports: () => false, escape: (value: string) => value },
    ResizeObserver: class { observe() {} unobserve() {} disconnect() {} },
    matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
  });
  browser.window.performance.getEntriesByType ??= () => [];
  browser.window.Element.prototype.scrollIntoView ??= () => {};
  browser.window.Element.prototype.getAnimations ??= () => [];
  served = [...document.querySelectorAll("main *")];
  const vm = browser.getInternalVMContext();
  for (const script of document.querySelectorAll("script")) runInContext(script.textContent ?? "", vm);
  runInContext(client, vm);
  (browser.window as unknown as { UiHydrationFixture: { hydrateProbe(): void } }).UiHydrationFixture.hydrateProbe();
}, 30_000);

afterAll(() => {
  expect(messages).toEqual([]);
  browser.window.close();
});

it("serves markup the strict style policy accepts", () => {
  expect(html).not.toMatch(/<[^>]+\sstyle=/);
});

it("adopts the served controls and swaps only the combobox placeholders", () => {
  const replaced = served.filter(element => !element.isConnected);
  const placeholders = [...new JSDOM(html).window.document.querySelectorAll("label")].filter(label => ["기술", "기술 추가", "회사"].includes(label.textContent!));
  expect(placeholders).toHaveLength(3);
  expect(replaced.filter(element => element.matches("button, select, [role=tab]"))).toEqual([]);
  press(button("누름 0"));
  return vi.waitFor(() => expect(button("누름 1")).toBe(served.find(element => element.textContent === "누름 1" && element.matches("button"))));
});

it("keeps typed text in controlled and uncontrolled fields", async () => {
  type(field("검색어"), "플랫폼");
  type(field("이름"), "노트북");
  await vi.waitFor(() => expect(document.querySelector("#name")?.textContent).toBe("노트북"));
  expect(field("검색어").value).toBe("플랫폼");
  expect(field("이름").value).toBe("노트북");
});

it.each([["대화상자", "설정", "닫기"], ["시트 열기", "필터", "시트 닫기"]])("opens %s with a name and returns focus when it closes", async (trigger, title, close) => {
  press(button(trigger));
  await vi.waitFor(() => expect(overlay(title)).toBeDefined());
  const dialog = overlay(title)!;
  expect(document.getElementById(dialog.getAttribute("aria-labelledby")!)?.textContent).toBe(title);
  await vi.waitFor(() => expect(dialog.contains(document.activeElement)).toBe(true));
  press(button(close));
  await vi.waitFor(() => expect(overlay(title)).toBeUndefined());
  await vi.waitFor(() => expect(document.activeElement).toBe(button(trigger)));
});

it("moves between tabs and shows the matching panel", async () => {
  const second = [...document.querySelectorAll<HTMLElement>('[role="tab"]')].find(tab => tab.textContent === "둘")!;
  press(second);
  await vi.waitFor(() => expect(second.getAttribute("aria-selected")).toBe("true"));
  await vi.waitFor(() => expect(document.getElementById(second.getAttribute("aria-controls")!)?.textContent).toBe("둘째 내용"));
});

it("chooses a combobox option by typing and pressing it", async () => {
  await vi.waitFor(() => expect(field("기술").getAttribute("role")).toBe("combobox"));
  type(field("기술"), "ru");
  await vi.waitFor(() => expect(shownOptions().map(option => option.textContent)).toEqual(["Rust"]));
  press(shownOptions()[0]);
  await vi.waitFor(() => expect(document.querySelector("#skill")?.textContent).toBe("rust"));
  expect(field("기술").value).toBe("Rust");
});

it("adds a searched skill to the filter form beside the ones it was served with", async () => {
  const form = document.querySelector("form")!;
  const skills = () => new browser.window.FormData(form).getAll("skill");
  await vi.waitFor(() => expect(field("기술 추가").getAttribute("role")).toBe("combobox"));
  expect(skills()).toEqual(["kotlin"]);
  type(field("기술 추가"), "rea");
  await vi.waitFor(() => expect(shownOptions().map(option => option.textContent)).toEqual(["React"]));
  press(shownOptions()[0]);
  await vi.waitFor(() => expect(skills()).toEqual(["kotlin", "react"]));
  expect(new browser.window.FormData(form).get("site")).toBe("site-1");
});
