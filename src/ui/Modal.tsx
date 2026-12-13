import { useRef, type ReactNode } from "react";
import { useModalFocus } from "./hooks";
import { Icon } from "./Icon";
import { c } from "./classes";

export function Modal({
  title,
  onClose,
  children,
}: {
  title: string;
  onClose?: () => void;
  children: ReactNode;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useModalFocus(ref, onClose);
  return (
    <div className={c("scrim")} onMouseDown={(e) => e.target === e.currentTarget && onClose?.()}>
      <div className={c("modal")} role="dialog" aria-modal="true" aria-label={title} ref={ref} tabIndex={-1}>
        <header>
          <h2>{title}</h2>
          {onClose && (
            <button type="button" className={c("ghost icon-btn")} onClick={onClose} aria-label="Close">
              <Icon name="x" />
            </button>
          )}
        </header>
        {children}
      </div>
    </div>
  );
}

/// Why something the person asked for did not happen, beside the button that asked.
export function FormError({ error }: { error: string | null }) {
  return error ? (
    <div className={c("form-error")} role="alert">
      {error}
    </div>
  ) : null;
}
