import { expect, it } from "vitest";
import { formatKoreanDate, formatInterval, formatTimestamp } from "../format";

it("dates a posting by the Korean calendar", () => {
  expect(formatKoreanDate("2026-09-21T14:59:59Z")).toBe("2026-09-21");
  expect(formatKoreanDate("2026-09-21T15:00:00Z")).toBe("2026-09-22");
});

it("keeps operational timestamps in UTC whatever offset they arrive with", () => {
  expect(formatTimestamp("2026-09-22T09:30:00+09:00")).toBe("2026-09-22 00:30 UTC");
});

it.each([[3600, "1시간"], [172_800, "2일"], [5400, "90분"], [61, "61초"]])("names %i seconds as %s", (seconds, label) => {
  expect(formatInterval(seconds)).toBe(label);
});
