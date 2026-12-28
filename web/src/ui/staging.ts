import { createContext, onCleanup, useContext } from "solid-js";

/** An edit a card holds unsaved: whether it holds one, and its save, which keeps it when refused. */
export interface HeldEdit {
  held: () => boolean;
  save: () => Promise<unknown>;
}

/**
 * The setup wizard around the cards it embeds (adoption.md, Path E; D-159): their saves are steps
 * toward its review, which applies them, so a saved revision doesn't lead to `/changes`; and its
 * Continue saves what they still hold.
 */
export interface Staging {
  /** Holds `edit` until the returned function lets it go. */
  hold: (edit: HeldEdit) => () => void;
}

export const StagingContext = createContext<Staging | null>(null);

/**
 * Whether the section around this is shown. The setup wizard keeps its steps mounted, hidden, so
 * their drafts survive Back; a dialog portalled to the body from a hidden step must close.
 */
export const ShownContext = createContext<() => boolean>(() => true);

/** Whether the content around this is currently shown (true outside the wizard's hidden steps). */
export function useShown(): () => boolean {
  return useContext(ShownContext);
}

/** Whether this is inside the setup wizard. */
export function useStaged(): boolean {
  return useContext(StagingContext) !== null;
}

/** Tells the wizard around a card, if any, about the edit it holds, while the card is shown. */
export function useHeldEdit(edit: HeldEdit): void {
  const staging = useContext(StagingContext);
  if (staging) onCleanup(staging.hold(edit));
}

/**
 * The wizard's side: the context's value, and `saveHeld`, which saves every held edit in turn
 * and resolves `false` at the first one still held after its save (refused, or invalid: the card
 * shows why).
 */
export function createStaging(): {
  staging: Staging;
  saveHeld: () => Promise<boolean>;
  /** A mounted card still holds unsaved edits. */
  hasHeld: () => boolean;
} {
  const edits = new Set<HeldEdit>();
  return {
    staging: {
      hold: (edit) => {
        edits.add(edit);
        return () => edits.delete(edit);
      },
    },
    saveHeld: async () => {
      for (const edit of [...edits]) {
        if (!edit.held()) continue;
        await edit.save();
        if (edit.held()) return false;
      }
      return true;
    },
    hasHeld: () => [...edits].some((edit) => edit.held()),
  };
}
