const KST_OFFSET = 9 * 3_600_000;

export function formatKoreanDate(iso: string) {
  return new Date(Date.parse(iso) + KST_OFFSET).toISOString().slice(0, 10);
}

export function formatTimestamp(iso: string) {
  return `${new Date(iso).toISOString().slice(0, 16).replace("T", " ")} UTC`;
}

export function formatInterval(seconds: number) {
  const units = [[86_400, "일"], [3_600, "시간"], [60, "분"]] as const;
  const unit = units.find(([size]) => seconds >= size && seconds % size === 0);
  return unit ? `${seconds / unit[0]}${unit[1]}` : `${seconds}초`;
}
