import { For } from "solid-js";
import { Badge } from "../../ui/Badge";
import { Link } from "../../ui/Link";
import { formatKoreanDate } from "~/lib/format";

const VISIBLE_SKILLS = 6;

export interface PostingCardProps {
  title: string; href: string; company: string; companyHref?: string;
  metadata?: readonly string[]; skills?: readonly string[]; updatedAt?: string;
}

export function PostingCard(props: PostingCardProps) {
  const hiddenSkills = () => Math.max(0, (props.skills?.length ?? 0) - VISIBLE_SKILLS);
  return (
    <article class="relative grid gap-3 rounded-xl border bg-card p-5 transition-colors hover:border-primary">
      <div class="grid gap-1">
        <h2 class="text-lg leading-snug"><Link look="quiet" class="after:absolute after:inset-0 after:rounded-xl" href={props.href}>{props.title}</Link></h2>
        <p>{props.companyHref
          ? <Link look="quiet" class="relative z-10 inline-block py-1 font-medium" href={props.companyHref}>{props.company}</Link>
          : <span class="font-medium">{props.company}</span>}</p>
      </div>
      {props.metadata?.length ? (
        <ul class="flex flex-wrap text-muted-foreground" aria-label="근무 조건">
          <For each={props.metadata}>{item => <li class="not-last:after:mx-2 not-last:after:content-['·']">{item}</li>}</For>
        </ul>
      ) : null}
      {props.skills?.length ? (
        <ul class="flex flex-wrap gap-1.5" aria-label="기술">
          <For each={props.skills.slice(0, VISIBLE_SKILLS)}>{skill => <li><Badge>{skill}</Badge></li>}</For>
          {hiddenSkills() > 0 && <li><Badge tone="outline">외 {hiddenSkills()}개</Badge></li>}
        </ul>
      ) : null}
      {props.updatedAt && <p class="text-sm text-muted-foreground"><time class="tabular-nums" datetime={props.updatedAt}>{formatKoreanDate(props.updatedAt)}</time> 업데이트</p>}
    </article>
  );
}
