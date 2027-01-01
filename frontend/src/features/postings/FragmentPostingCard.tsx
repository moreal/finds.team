import type { DiscoveryOperations_job$key } from "../../__generated__/DiscoveryOperations_job.graphql";
import { jobCard } from "../../relay/DiscoveryOperations";
import { useFragment } from "../../relay/fragments";
import { JobCard } from "./JobCard";

export function FragmentPostingCard(props: { job: DiscoveryOperations_job$key }) {
  const job = useFragment(jobCard, () => props.job);
  return <JobCard item={job()} />;
}
