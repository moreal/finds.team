import { useAsyncOptions } from "@ui-sdk/solid/async-options";
import { createMemo, createSignal, For, onSettled } from "solid-js";
import { Button } from "../../ui/Button";
import { Combobox, MultiCombobox, type ComboboxOption } from "../../ui/Combobox";
import { IconButton } from "../../ui/IconButton";
import { CloseIcon } from "../../ui/icons";
import { Link } from "../../ui/Link";
import { Select } from "../../ui/Select";
import { TextField } from "../../ui/TextField";
import { parseJobSearch, serializeJobSearch } from "./filterCodec";
import type { JobSearchState, ParseResult } from "./filterSchema";
import { choices, skillConditions, splitSkill, type ChoiceKey, type FilterNames } from "./vocabulary";

export function jobSearchFromForm(data: FormData): ParseResult {
  const params = new URLSearchParams();
  for (const [key, value] of data) if (typeof value === "string" && value.trim()) params.append(key, value);
  return parseJobSearch(params.toString());
}

export interface FilterBuilderProps {
  state: JobSearchState;
  names: FilterNames;
  searchSkills: (query: string) => Promise<ComboboxOption[]>;
  loadCompanies: () => Promise<ComboboxOption[]>;
  onApply?: (data: FormData) => void;
}

function SkillFilter(props: Pick<FilterBuilderProps, "names" | "searchSkills"> & { value: string[] }) {
  let group!: HTMLFieldSetElement;
  const committed = createMemo(() => props.value.join("\n"));
  const [selected, setSelected] = createSignal<string[]>(() => committed().split("\n").filter(Boolean));
  const [found, setFound] = createSignal<ReadonlyMap<string, string>>(new Map());
  const skills = useAsyncOptions(async (query: string) => {
    const options = await props.searchSkills(query);
    setFound(previous => new Map([...previous, ...options.map(option => [option.value, option.label] as const)]));
    return options;
  }, { debounce: 200 });
  const nameOf = (slug: string) => props.names.skills.get(slug) ?? found().get(slug) ?? slug;
  function choose(slugs: string[]) {
    setSelected(current => [
      ...current.filter(encoded => slugs.includes(splitSkill(encoded).slug)),
      ...slugs.filter(slug => !current.some(encoded => splitSkill(encoded).slug === slug)),
    ]);
  }
  function remove(index: number) {
    setSelected(current => current.filter((_, position) => position !== index));
    onSettled(() => group.querySelector<HTMLInputElement>('input[role="combobox"]')?.focus());
  }
  return (
    <fieldset ref={group} class="grid gap-3">
      <legend class="sr-only">기술</legend>
      <MultiCombobox label="기술 추가" placeholder="Kotlin, React…" values={[...new Set(selected().map(encoded => splitSkill(encoded).slug))]}
        onChange={choose} options={skills.items} onServerSearch={skills.setQuery} onOpen={() => { if (!skills.items.length) skills.reload(); }}
        statusMessage={skills.status === "error" ? "기술 목록을 불러오지 못했어요." : skills.status === "loading" && !skills.items.length ? "불러오는 중이에요." : undefined}
        beforeHydration={<TextField name="skill" label="기술 추가" placeholder="Kotlin, React…" />} />
      {selected().length > 0 && (
        <ul aria-label="선택한 기술" class="grid gap-3">
          <For each={selected()} keyed={false}>{(encoded, index) => {
            const name = () => nameOf(splitSkill(encoded()).slug);
            return (
              <li class="grid grid-cols-[minmax(0,1fr)_auto] items-end gap-1">
                <Select name="skill" label={`${name()} 조건`} value={encoded()} options={skillConditions(encoded())}
                  onChange={value => setSelected(current => current.map((item, position) => position === index ? value : item))} />
                <IconButton variant="ghost" label={`${name()} 조건 지우기`} onClick={() => remove(index)}><CloseIcon class="size-5" /></IconButton>
              </li>
            );
          }}</For>
        </ul>
      )}
    </fieldset>
  );
}

function CompanyFilter(props: Pick<FilterBuilderProps, "names" | "loadCompanies"> & { value: string }) {
  const committed = createMemo(() => props.value);
  const [selected, setSelected] = createSignal(() => committed());
  const companies = useAsyncOptions(() => props.loadCompanies());
  const options = createMemo(() => selected() && !companies.items.some(company => company.value === selected())
    ? [{ value: selected(), label: props.names.company ?? "선택한 회사" }, ...companies.items] : companies.items);
  return (
    <>
      {selected() && <input type="hidden" name="site" value={selected()} />}
      <Combobox label="회사" placeholder="회사 이름" value={selected()} onChange={setSelected} options={options()}
        onOpen={() => { if (!companies.items.length) companies.reload(); }}
        statusMessage={companies.status === "error" ? "회사 목록을 불러오지 못했어요." : companies.status === "loading" ? "불러오는 중이에요." : undefined}
        beforeHydration={<TextField label="회사" placeholder="회사 이름" value={selected() && (props.names.company ?? "선택한 회사")} disabled />} />
    </>
  );
}

export function FilterBuilder(props: FilterBuilderProps) {
  const params = createMemo(() => new URLSearchParams(serializeJobSearch(props.state)));
  return (
    <form method="get" action="/jobs" class="grid gap-5" onSubmit={event => {
      if (!props.onApply) return;
      event.preventDefault();
      props.onApply(new FormData(event.currentTarget));
    }}>
      {props.state.text && <input type="hidden" name="q" value={props.state.text} />}
      {props.state.order && <input type="hidden" name="order" value={params().get("order") ?? ""} />}
      <SkillFilter value={params().getAll("skill")} names={props.names} searchSkills={props.searchSkills} />
      <For each={Object.keys(choices) as ChoiceKey[]}>{key => (
        <Select name={key} label={choices[key].label} value={params().get(key) ?? ""} options={[{ value: "", label: "전체" }, ...choices[key].options]} />
      )}</For>
      <CompanyFilter value={props.state.siteId ?? ""} names={props.names} loadCompanies={props.loadCompanies} />
      <div class="grid gap-2">
        <Button type="submit">필터 적용</Button>
        <Link look="button-secondary" class="w-full no-underline" href={`/jobs${serializeJobSearch({ text: props.state.text, skills: [] })}`}>필터 초기화</Link>
      </div>
    </form>
  );
}
