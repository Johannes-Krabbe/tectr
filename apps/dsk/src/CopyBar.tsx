// Shows that a pane is in copy mode and which kind of selecting, with what ends it, and the
// box a search is typed in. It floats over the pane's top corner, so nothing moves under the
// cursor when copy mode starts.

import { type RefObject, useState } from "react";
import { type CopyMode, endSearch, stopCopy, useCopyView } from "./copyMode";
import { claim } from "./keybinds";
import { Icon } from "./ui/Icon";

const LABELS: Record<CopyMode, string> = {
  normal: "Copy mode",
  visual: "Visual",
  visual_line: "Visual line",
};

export function CopyBar({ root }: { root: RefObject<HTMLElement | null> }) {
  const view = useCopyView();
  if (!view || view.root !== root.current) return null;
  // Clicking this mustn't take the keyboard from the pane, which would end copy mode.
  const keepFocus = (event: { preventDefault(): void }) => event.preventDefault();
  return (
    <div className="copy-bar">
      {view.searching ? (
        <SearchBox backward={view.searching.backward} />
      ) : (
        <span className="copy-bar-mode">{LABELS[view.mode]}</span>
      )}
      <button
        type="button"
        className="button small"
        title="Stop copying (q)"
        onMouseDown={keepFocus}
        onClick={stopCopy}
      >
        Done
      </button>
    </div>
  );
}

function SearchBox({ backward }: { backward: boolean }) {
  const [query, setQuery] = useState("");
  return (
    <div className="copy-bar-search">
      <Icon name="search" />
      <input
        // It only shows once / or ? is pressed, to type into straight away.
        autoFocus
        value={query}
        placeholder={backward ? "Search back" : "Search"}
        aria-label={backward ? "Search back" : "Search"}
        spellCheck={false}
        autoCorrect="off"
        autoCapitalize="off"
        onChange={(event) => setQuery(event.target.value)}
        onBlur={() => endSearch(null)}
        onKeyDown={(event) => {
          if (event.nativeEvent.isComposing) return;
          // Vim's keys for its search line, like the rest of copy mode. Claimed, so the
          // pane doesn't take them as its own Enter and Esc too.
          if (event.key !== "Enter" && event.key !== "Escape") return;
          event.preventDefault();
          claim(event);
          endSearch(event.key === "Enter" ? query : null);
        }}
      />
    </div>
  );
}
