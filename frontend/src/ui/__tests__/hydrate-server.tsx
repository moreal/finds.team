import { generateHydrationScript, renderToString } from "@solidjs/web";
import { HydrationProbe } from "./HydrationProbe";

export const renderProbe = () =>
  `${generateHydrationScript({ nonce: "hydration-test" })}<div id="root">${renderToString(() => <HydrationProbe />, { manifest: {}, nonce: "hydration-test" })}</div>`;
