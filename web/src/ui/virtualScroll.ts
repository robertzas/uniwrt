/**
 * Scrolls a virtualized list's focusable scroll box from the keyboard (Arrow, Page, Home, End).
 * The box listens on itself, so events from rows inside it are left alone.
 */
export function scrollListByKey(event: KeyboardEvent, rowHeight: number): void {
  const scroll = event.currentTarget;
  if (!(scroll instanceof HTMLElement) || event.target !== scroll) return;
  if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey) return;
  const viewport = scroll.clientHeight || 400;
  const page = Math.max(rowHeight, viewport - rowHeight);
  const max = Math.max(0, scroll.scrollHeight - viewport);
  let next: number;
  switch (event.key) {
    case "ArrowDown":
      next = scroll.scrollTop + rowHeight;
      break;
    case "ArrowUp":
      next = scroll.scrollTop - rowHeight;
      break;
    case "PageDown":
      next = scroll.scrollTop + page;
      break;
    case "PageUp":
      next = scroll.scrollTop - page;
      break;
    case "Home":
      next = 0;
      break;
    case "End":
      next = max;
      break;
    default:
      return;
  }
  event.preventDefault();
  scroll.scrollTop = Math.min(max, Math.max(0, next));
  scroll.dispatchEvent(new Event("scroll"));
}
