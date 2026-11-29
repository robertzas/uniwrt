import { Router } from "lucide";
import { Card } from "./Card";
import { Icon, type IconNode } from "./Icon";

/** A titled note with one next step, a link styled as the primary button. */
export function ActionNote(props: {
  title: string;
  text: string;
  label: string;
  href: string;
  icon?: IconNode;
}) {
  return (
    <Card class="flex flex-wrap items-center gap-x-4 gap-y-3 border-accent/40 px-4 py-3">
      <Icon icon={props.icon ?? Router} class="size-5 shrink-0 text-accent" />
      <div class="min-w-0 flex-1 text-sm">
        <p class="font-medium text-fg">{props.title}</p>
        <p class="mt-0.5 text-fg-muted">{props.text}</p>
      </div>
      <a
        href={props.href}
        class="inline-flex h-8 shrink-0 items-center rounded-control bg-accent-fill px-3 font-medium text-on-accent text-sm hover:brightness-110"
      >
        {props.label}
      </a>
    </Card>
  );
}
