import { createSignal } from "solid-js";

import { Button } from "../../src/ui/Button";
import { Dialog } from "../../src/ui/Dialog";
import { Select } from "../../src/ui/Select";

export function RegressionControls() {
  const [open, setOpen] = createSignal(false);
  const options = [{ value: "all", label: "All roles" }, { value: "engineering", label: "Engineering" }];
  const [selected, setSelected] = createSignal("all");

  return (
    <>
      <Dialog trigger="Keyboard cases" title="Keyboard cases" closeLabel="Close keyboard cases">
        <p>Every visible field must remain reachable in a small dialog, including native editable text.</p>
        <Button variant="secondary">Before hidden</Button>
        <span class="invisible"><Button variant="secondary">Hidden action</Button></span>
        <Button variant="secondary">After hidden</Button>
        <div contenteditable="true" role="textbox" aria-label="Native editable">Editable text</div>
        <Button variant="secondary">After editable</Button>
      </Dialog>
      <Dialog trigger="Held dialog" title="Held preferences" closeLabel="Dismiss held dialog"
        open={open()} onOpenChange={next => { if (next) setOpen(true); }}
        actions={<Button onClick={() => setOpen(false)}>Accept external close</Button>} />
      <output aria-label="Held dialog state">{open() ? "open" : "closed"}</output>
      <form>
        <Select label="Held role" name="held-role" options={options} value={selected()} onChange={() => undefined} />
        <output aria-label="Held role state">{options.find(option => option.value === selected())?.label}</output>
      </form>
      <Button variant="secondary" onClick={() => setSelected("engineering")}>Select engineering externally</Button>
      <Button variant="secondary" onClick={() => setSelected("all")}>Select all externally</Button>
    </>
  );
}
