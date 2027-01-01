import type { JSX } from "@solidjs/web";
import { omit } from "solid-js";
import { cn } from "~/lib/utils";
import { BackIcon } from "./icons";
import { Link } from "./Link";

const widths = { narrow: "max-w-md", regular: "max-w-5xl", wide: "max-w-7xl" };

export type PageProps = Omit<JSX.HTMLAttributes<HTMLElement>, "class" | "id"> & { width?: keyof typeof widths; class?: string };

export function Page(props: PageProps) {
  return <main {...omit(props, "width", "class")} id="content"
    class={cn("mx-auto w-full px-4 pt-6 pb-16 sm:px-6 sm:pt-10", widths[props.width ?? "regular"], props.class)} />;
}

export function PageTitle(props: { children: JSX.Element }) {
  return <h1 class="text-2xl leading-tight sm:text-3xl">{props.children}</h1>;
}

export function BackToJobs() {
  return <Link href="/jobs" class="mb-4 text-muted-foreground no-underline hover:text-primary hover:underline"><BackIcon />채용 공고 목록</Link>;
}
