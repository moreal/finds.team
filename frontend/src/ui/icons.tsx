// Lucide icons (https://lucide.dev), ISC License, Copyright (c) Lucide Icons and Contributors.
import type { JSX } from "@solidjs/web";

function Icon(props: { children: JSX.Element; class?: string }) {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"
      stroke-linejoin="round" aria-hidden="true" class={`size-4 shrink-0 ${props.class ?? ""}`}>
      {props.children}
    </svg>
  );
}

export type IconProps = { class?: string };
export const SearchIcon = (props: IconProps) => <Icon class={props.class}><circle cx="11" cy="11" r="8" /><path d="m21 21-4.3-4.3" /></Icon>;
export const CloseIcon = (props: IconProps) => <Icon class={props.class}><path d="M18 6 6 18" /><path d="m6 6 12 12" /></Icon>;
export const FilterIcon = (props: IconProps) => <Icon class={props.class}><path d="M3 6h18" /><path d="M7 12h10" /><path d="M10 18h4" /></Icon>;
export const ExternalIcon = (props: IconProps) => <Icon class={props.class}><path d="M15 3h6v6" /><path d="M10 14 21 3" /><path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6" /></Icon>;
export const BackIcon = (props: IconProps) => <Icon class={props.class}><path d="m12 19-7-7 7-7" /><path d="M19 12H5" /></Icon>;
