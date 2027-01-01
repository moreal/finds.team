import { createSignal } from "solid-js";
import { FilterBuilder } from "../../features/postings/FilterBuilder";
import { Button } from "../Button";
import { Combobox } from "../Combobox";
import { Dialog } from "../Dialog";
import { Popover } from "../Popover";
import { BottomSheet } from "../BottomSheet";
import { Tabs } from "../Tabs";
import { TextField } from "../TextField";

const options = [{ value: "solid", label: "Solid" }, { value: "rust", label: "Rust" }];

export function HydrationProbe() {
  const [count, setCount] = createSignal(0);
  const [tab, setTab] = createSignal("one");
  const [skill, setSkill] = createSignal("");
  const [name, setName] = createSignal("");
  return (
    <main>
      <Button onClick={() => setCount(value => value + 1)}>{`누름 ${count()}`}</Button>
      <TextField label="검색어" value="서버 값" />
      <TextField label="이름" value={name()} onValueChange={setName} />
      <output id="name">{name()}</output>
      <Dialog trigger="대화상자" title="설정" description="설명" closeLabel="닫기" />
      <BottomSheet trigger="시트" triggerLabel="시트 열기" title="필터" closeLabel="시트 닫기" />
      <Popover trigger="안내" title="수집 기준" />
      <Tabs label="보기" value={tab()} onChange={setTab} tabs={[{ value: "one", label: "하나", content: "첫 내용" }, { value: "two", label: "둘", content: "둘째 내용" }]} />
      <Combobox label="기술" options={options} value={skill()} onChange={setSkill} />
      <output id="skill">{skill()}</output>
      <FilterBuilder state={{ skills: [{ slug: "kotlin", exclude: false }], siteId: "site-1" }} names={{ skills: new Map([["kotlin", "Kotlin"]]), company: "당근" }}
        searchSkills={async () => [{ value: "react", label: "React" }]} loadCompanies={async () => [{ value: "site-2", label: "토스" }]} />
    </main>
  );
}
