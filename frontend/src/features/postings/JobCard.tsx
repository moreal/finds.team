import type { DiscoveryOperations_job$data } from "../../__generated__/DiscoveryOperations_job.graphql";
import { PostingCard } from "./PostingCard";
import { knownLabel } from "./vocabulary";

const levelOrder = ["REQUIRED", "PREFERRED", "MENTIONED"];

export function JobCard(props: { item: DiscoveryOperations_job$data }) {
  const classification = () => props.item.classification;
  const metadata = () => [
    classification()?.location?.displayName,
    knownLabel("employment", classification()?.employment?.value),
    knownLabel("remote", classification()?.remote?.value),
  ].filter((value): value is string => !!value);
  const skills = () => [...classification()?.skills ?? []]
    .sort((a, b) => levelOrder.indexOf(a.level) - levelOrder.indexOf(b.level))
    .map(item => item.skill?.displayName ?? item.text);
  return <PostingCard title={props.item.title} href={`/jobs/${encodeURIComponent(props.item.id)}`}
    company={props.item.careerSite.displayName} companyHref={`/companies/${encodeURIComponent(props.item.careerSite.slug)}`}
    metadata={metadata()} skills={[...new Set(skills())]} updatedAt={props.item.updatedAt} />;
}
