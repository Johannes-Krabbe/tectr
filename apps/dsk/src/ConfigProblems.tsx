import { useState } from "react";

/** What's wrong with the config, at the top of the panel, since there's no settings screen to
 * show it on. The first problem is in view and the rest a click away. Putting it away lasts
 * until the problems change, so a new mistake always shows. */
export function ConfigProblems({ problems, onOpen }: { problems: string[]; onOpen: () => void }) {
  const key = problems.join("\n");
  const [dismissed, setDismissed] = useState<string | null>(null);
  const [expanded, setExpanded] = useState(false);
  if (problems.length === 0 || dismissed === key) return null;
  const shown = expanded ? problems : problems.slice(0, 1);
  const more = problems.length - 1;
  return (
    <div className="config-problems" role="status">
      <div className="config-problems-list">
        {shown.map((problem) => (
          <p key={problem} className="config-problem">
            {problem}
          </p>
        ))}
      </div>
      {/* Focus stays in the pane, where the keys are. */}
      {more > 0 && (
        <button
          className="button small"
          aria-expanded={expanded}
          onMouseDown={(event) => event.preventDefault()}
          onClick={() => setExpanded(!expanded)}
        >
          {expanded ? "Show one" : `${more} more`}
        </button>
      )}
      <button className="button small" onMouseDown={(event) => event.preventDefault()} onClick={onOpen}>
        Open config
      </button>
      <button
        className="button small"
        title="Hide until the problems change"
        onMouseDown={(event) => event.preventDefault()}
        onClick={() => setDismissed(key)}
      >
        Hide
      </button>
    </div>
  );
}
