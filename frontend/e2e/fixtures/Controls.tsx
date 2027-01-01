import { createSignal } from "solid-js";

import { Button } from "../../src/ui/Button";
import { Dialog } from "../../src/ui/Dialog";
import { Select } from "../../src/ui/Select";
import { CompositeControls } from "./CompositeControls";
import { RegressionControls } from "./RegressionControls";

export function Controls() {
  const options = [{ value: "all", label: "All roles" }, { value: "engineering", label: "Engineering" }];
  const [selected, setSelected] = createSignal("all");
  const [open, setOpen] = createSignal(false);
  return (
    <main>
      <Button variant="secondary">Before controls</Button>
      <Dialog trigger="Edit preferences" title="Preferences" description="Choose your preferences." closeLabel="Close preferences">
        <Button variant="secondary">First action</Button>
        <Button variant="secondary">Last action</Button>
      </Dialog>
      <form>
        <Select label="Role" name="role" options={options} value={selected()} onChange={setSelected} />
        <output aria-label="Selected role">{options.find(option => option.value === selected())?.label}</output>
      </form>
      <Dialog trigger="Controlled dialog" title="Controlled preferences" closeLabel="Dismiss controlled dialog"
        open={open()} onOpenChange={setOpen} actions={<Button onClick={() => setOpen(false)}>Finish</Button>} />
      <Button variant="secondary" onClick={() => setOpen(true)}>Open externally</Button>
      <output aria-label="Controlled dialog state">{open() ? "open" : "closed"}</output>
      <RegressionControls />
      <CompositeControls />
    </main>
  );
}
