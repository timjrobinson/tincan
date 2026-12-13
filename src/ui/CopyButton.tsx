import { useEffect, useRef, useState } from "react";
import { copyText } from "../api/shell";
import { toast } from "../state";
import { Icon } from "./Icon";
import { c } from "./classes";

/// Something to hand to someone else, with the button that copies it. It says "Copied"
/// only if the text really reached the clipboard.
export function CopyCode({ text }: { text: string }) {
  const [copied, setCopied] = useState(false);
  const timer = useRef<number>(undefined);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  return (
    <div className={c("code")}>
      <code>{text}</code>
      <button
        type="button"
        className={c("primary")}
        onClick={async () => {
          if (!(await copyText(text))) {
            toast("That could not be copied. Select the code and copy it by hand.");
            return;
          }
          setCopied(true);
          window.clearTimeout(timer.current);
          timer.current = window.setTimeout(() => setCopied(false), 2000);
        }}
      >
        <Icon name={copied ? "check" : "copy"} size={16} />
        {copied ? "Copied" : "Copy"}
      </button>
    </div>
  );
}
