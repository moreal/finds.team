import type { SelectOption } from "../../ui/Select";

export const choices = {
  role: { label: "직무", options: [
    { value: "backend", label: "백엔드" }, { value: "frontend", label: "프런트엔드" }, { value: "fullstack", label: "풀스택" },
    { value: "mobile", label: "모바일" }, { value: "data", label: "데이터" }, { value: "devops", label: "DevOps" },
    { value: "design", label: "디자인" }, { value: "product", label: "프로덕트" }, { value: "qa", label: "QA" }, { value: "unknown", label: "미분류" },
  ] },
  employment: { label: "고용 형태", options: [
    { value: "full-time", label: "정규직" }, { value: "part-time", label: "시간제" }, { value: "contract", label: "계약직" },
    { value: "internship", label: "인턴" }, { value: "unknown", label: "미분류" },
  ] },
  remote: { label: "근무 방식", options: [
    { value: "remote", label: "원격" }, { value: "hybrid", label: "하이브리드" }, { value: "onsite", label: "출근" }, { value: "unknown", label: "미분류" },
  ] },
  updated: { label: "업데이트", options: [
    { value: "24h", label: "최근 24시간" }, { value: "7d", label: "최근 7일" }, { value: "30d", label: "최근 30일" },
  ] },
} satisfies Record<string, { label: string; options: SelectOption[] }>;

export type ChoiceKey = keyof typeof choices;
const isChoice = (key: string): key is ChoiceKey => Object.hasOwn(choices, key);

export function knownLabel(key: "employment" | "remote", value: string | undefined) {
  if (!value || value === "UNKNOWN") return undefined;
  return choices[key].options.find(option => option.value === value.toLowerCase().replaceAll("_", "-"))?.label;
}

const skillLevels: Record<string, string> = { required: "필수", preferred: "우대", mentioned: "언급" };

export function splitSkill(encoded: string) {
  const exclude = encoded.startsWith("-");
  const [slug, level = ""] = encoded.slice(exclude ? 1 : 0).split(":");
  return { slug, level, exclude };
}

export function skillConditions(encoded: string): SelectOption[] {
  const { slug, level, exclude } = splitSkill(encoded);
  return [
    { value: slug, label: "포함" },
    { value: `${slug}:required`, label: "필수 기술로 포함" },
    { value: `${slug}:preferred`, label: "우대 기술로 포함" },
    { value: `${slug}:mentioned`, label: "언급만 포함" },
    { value: `-${slug}`, label: "제외" },
    ...(exclude && level ? [{ value: encoded, label: `${skillLevels[level]} 기술이면 제외` }] : []),
  ];
}

export interface FilterNames { skills: ReadonlyMap<string, string>; company?: string }

export function describeConstraint(key: string, value: string, names: FilterNames) {
  if (isChoice(key)) return `${choices[key].label}: ${choices[key].options.find(option => option.value === value)?.label ?? value}`;
  if (key === "site") return `회사: ${names.company ?? "선택한 회사"}`;
  if (key === "skill") {
    const { slug, level, exclude } = splitSkill(value);
    const detail = [skillLevels[level], exclude && "제외"].filter(Boolean).join(" ");
    return `기술: ${names.skills.get(slug) ?? slug}${detail ? ` (${detail})` : ""}`;
  }
  return `검색어: ${value}`;
}
