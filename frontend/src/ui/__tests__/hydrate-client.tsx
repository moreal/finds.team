import { hydrate } from "@solidjs/web";
import { HydrationProbe } from "./HydrationProbe";

export const hydrateProbe = () => hydrate(() => <HydrationProbe />, document.getElementById("root")!);
