import { For } from "solid-js";
import { Button } from "../../ui/Button";
import { SearchIcon } from "../../ui/icons";
import { TextField } from "../../ui/TextField";
import { serializeJobSearch } from "./filterCodec";
import type { JobSearchState } from "./filterSchema";

export function JobSearch(props: { state: JobSearchState; onSearch: (text: string) => void; ref?: (form: HTMLFormElement) => void }) {
  const applied = () => [...new URLSearchParams(serializeJobSearch({ ...props.state, text: undefined }))];
  return (
    <form ref={props.ref} role="search" aria-label="공고 검색" method="get" action="/jobs" class="grid grid-cols-[minmax(0,1fr)_auto] gap-2" onSubmit={event => {
      event.preventDefault();
      props.onSearch(String(new FormData(event.currentTarget).get("q") ?? ""));
    }}>
      <For each={applied()}>{([key, value]) => <input type="hidden" name={key} value={value} />}</For>
      <TextField name="q" label="검색어" hideLabel type="search" enterkeyhint="search" value={props.state.text} placeholder="공고 제목이나 내용으로 검색" class="min-h-12" />
      <Button type="submit" class="min-h-12 px-5 whitespace-nowrap"><SearchIcon />검색</Button>
    </form>
  );
}
