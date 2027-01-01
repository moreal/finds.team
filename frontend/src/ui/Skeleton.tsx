import { Skeleton as SkeletonPrimitive } from "~/components/ui/skeleton";
import { cn } from "~/lib/utils";

const shapes = { line: "h-6 w-full", card: "h-40 w-full rounded-xl", circle: "size-11 rounded-full" };

/** A placeholder; its containing data surface owns the loading announcement. */
export function Skeleton(props: { shape?: keyof typeof shapes; class?: string }) {
  return <SkeletonPrimitive aria-hidden="true" class={cn(shapes[props.shape ?? "line"], props.class)} />;
}
