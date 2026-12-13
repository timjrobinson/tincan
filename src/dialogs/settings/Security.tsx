import { useEffect, useState } from "react";
import { errorCode, errorText, invoke } from "../../api/core";
import { toast } from "../../state";
import { useAction } from "../../ui/hooks";
import { FormError } from "../../ui/Modal";
import { c } from "../classes";

/// The optional password this device's keys are stored under.
export function Security() {
  const [has, setHas] = useState<boolean | null>(null);
  const [unknown, setUnknown] = useState<string | null>(null);
  const [open, setOpen] = useState(false);
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [again, setAgain] = useState("");
  const { busy, error, go } = useAction();
  useEffect(() => {
    let live = true;
    invoke<{ password: boolean }>("get_security").then(
      (s) => live && setHas(s.password),
      (err) => live && setUnknown(errorText(err)),
    );
    return () => {
      live = false;
    };
  }, []);
  if (has === null) {
    return unknown ? (
      <section>
        <h3>Security</h3>
        <FormError error={`Whether a password is set could not be read: ${unknown}`} />
      </section>
    ) : null;
  }

  const change = (password: string | null) =>
    go(async () => {
      try {
        await invoke("set_password", { current: has ? current : null, new: password });
      } catch (err) {
        if (errorCode(err) === "bad_password") throw new Error("That is not the current password.", { cause: err });
        throw err;
      }
      setHas(password !== null);
      setOpen(false);
      setCurrent("");
      setNext("");
      setAgain("");
      toast(password === null ? "Password removed" : "Password set", "info");
    });
  const ready = next !== "" && next === again && (!has || current !== "");

  return (
    <section>
      <h3>Security</h3>
      <div className={c("row")}>
        <span>
          {has
            ? "Tincan asks for your password when it starts"
            : "Ask for a password or passcode when Tincan starts"}
        </span>
        <button type="button" className={c("small")} onClick={() => setOpen(!open)}>
          {open ? "Cancel" : has ? "Change" : "Set a password"}
        </button>
      </div>
      {open && (
        <form
          className={c("security")}
          onSubmit={(e) => {
            e.preventDefault();
            if (ready) void change(next);
          }}
        >
          {has && (
            <input
              type="password"
              value={current}
              onChange={(e) => setCurrent(e.target.value)}
              placeholder="Current password"
              aria-label="Current password"
              autoComplete="current-password"
            />
          )}
          <input
            type="password"
            value={next}
            onChange={(e) => setNext(e.target.value)}
            placeholder={has ? "New password" : "Password or passcode"}
            aria-label="New password"
            autoComplete="new-password"
          />
          <input
            type="password"
            value={again}
            onChange={(e) => setAgain(e.target.value)}
            placeholder="The same again"
            aria-label="New password again"
            autoComplete="new-password"
          />
          <p className={c("menu-note")}>
            This device's keys are stored encrypted with it; your message history and pictures
            are not. It cannot be recovered: forget it and your profile on this device is gone.
            The longer it is, the harder it is to guess for someone who has a copy of your data.
          </p>
          <FormError error={error} />
          <div className={c("row")}>
            {has ? (
              <button
                type="button"
                className={c("small danger")}
                disabled={busy || current === ""}
                onClick={() => void change(null)}
              >
                Remove password
              </button>
            ) : (
              <span />
            )}
            <button className={c("primary")} disabled={busy || !ready}>
              {busy ? "Saving…" : has ? "Change password" : "Set password"}
            </button>
          </div>
        </form>
      )}
    </section>
  );
}
