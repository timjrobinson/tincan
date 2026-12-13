import { useMenu } from "./hooks";
import { Icon } from "./Icon";
import { c } from "./classes";

/// A drop-down list drawn inside the page. (A `<select>` opens a window of the system's
/// own, which Steam's game mode mistakes for the app's and rearranges the screen around.)
export function Picker<T extends string | number>({
  label,
  value,
  options,
  onChange,
  disabled,
}: {
  label: string;
  value: T;
  options: [T, string][];
  onChange: (value: T) => void;
  disabled?: boolean;
}) {
  const menu = useMenu();
  const current = options.find(([v]) => v === value)?.[1] ?? "Custom";
  return (
    <div className={c("picker")} ref={menu.root}>
      <button
        type="button"
        className={c("picker-button")}
        aria-label={`${label}: ${current}`}
        aria-haspopup="listbox"
        disabled={disabled}
        {...menu.trigger}
      >
        <span>{current}</span>
        <Icon name="chevron" size={15} />
      </button>
      {menu.open && (
        <div className={c("picker-list")} role="listbox" aria-label={label} {...menu.list}>
          {options.map(([v, text]) => (
            <button
              type="button"
              key={v}
              role="option"
              aria-selected={v === value}
              onClick={menu.pick(() => {
                if (v !== value) onChange(v);
              })}
            >
              {text}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
