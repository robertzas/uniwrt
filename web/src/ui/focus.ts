/** Focus a control that appears in place, such as an inline confirmation's primary action. */
export function focusOnMount(element: HTMLElement) {
  queueMicrotask(() => {
    if (element.isConnected) element.focus({ preventScroll: true });
  });
}
