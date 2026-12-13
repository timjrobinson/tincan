import qrcode from "qrcode-generator";
import { useEffect, useMemo, useState } from "react";
import { errorText, invoke } from "../api/core";
import type { LinkOffer } from "../api/types";
import { useStore } from "../state";
import { CopyCode } from "../ui/CopyButton";
import { FormError, Modal } from "../ui/Modal";
import { c } from "./classes";

/// How long a code is said to last when the core does not say.
const TEN_MINUTES = 10 * 60 * 1000;

function QrCode({ text }: { text: string }) {
  const path = useMemo(() => {
    // Capitals and digits only pack much tighter into a QR code.
    const qr = qrcode(0, "M");
    qr.addData(text.toUpperCase(), "Alphanumeric");
    qr.make();
    const n = qr.getModuleCount();
    let d = "";
    for (let r = 0; r < n; r++) {
      for (let c = 0; c < n; c++) if (qr.isDark(r, c)) d += `M${c + 2} ${r + 2}h1v1h-1z`;
    }
    return { d, size: n + 4 };
  }, [text]);
  return (
    <svg className={c("qr")} viewBox={`0 0 ${path.size} ${path.size}`} role="img" aria-label="Device code as a QR code">
      <rect className={c("qr-paper")} width={path.size} height={path.size} />
      <path className={c("qr-ink")} d={path.d} />
    </svg>
  );
}

type Offer =
  | { at: "making" }
  | { at: "shown"; code: string }
  | { at: "expired" }
  | { at: "failed"; why: string };

/// Shows a one-time code that makes another phone or computer a device of this person.
///
/// Each code shown is an offer of its own: it is cancelled by name when this goes away
/// (so cancelling an old one can never take down a newer one), it runs out when the core
/// says it does, and it is done when the core says a device used *that* code. Another
/// device being linked somewhere else at the same moment is not mistaken for it.
export function AddDevice({ onClose }: { onClose: () => void }) {
  const [offer, setOffer] = useState<Offer>({ at: "making" });
  const [round, setRound] = useState(0);
  const used = useStore((s) => offer.at === "shown" && !!s.linked[offer.code]);

  useEffect(() => {
    let current = true;
    let timer: number | undefined;
    let made: string | null = null;
    const cancel = (code: string) => void invoke("link_cancel", { code }).catch(() => {});
    invoke<LinkOffer>("link_start").then(
      (o) => {
        if (!current) return cancel(o.code);
        made = o.code;
        setOffer({ at: "shown", code: o.code });
        const left = Math.max(0, (o.expires ?? Date.now() + TEN_MINUTES) - Date.now());
        timer = window.setTimeout(() => current && setOffer({ at: "expired" }), left);
      },
      (err) => current && setOffer({ at: "failed", why: errorText(err) }),
    );
    return () => {
      current = false;
      window.clearTimeout(timer);
      if (made) cancel(made);
    };
  }, [round]);

  const again = () => {
    setOffer({ at: "making" });
    setRound((n) => n + 1);
  };

  if (used) {
    return (
      <Modal title="Device added" onClose={onClose}>
        <p>
          That device is now you as well. It is joining your chatrooms: straight away for the ones
          you own here, and for the others as soon as their owner is online.
        </p>
        <div className={c("actions")}>
          <button type="button" className={c("primary")} onClick={onClose}>
            Done
          </button>
        </div>
      </Modal>
    );
  }
  return (
    <Modal title="Add a device" onClose={onClose}>
      <p>
        Install Tincan on your other phone or computer, choose{" "}
        <em>I already use Tincan on another device</em> on its first screen, and give it this code.
      </p>
      {offer.at === "shown" && (
        <>
          <QrCode text={offer.code} />
          <CopyCode text={offer.code} />
        </>
      )}
      {offer.at === "making" && <div className={c("loading")}>Making a code…</div>}
      {offer.at === "expired" && (
        <div className={c("row")}>
          <span>That code has run out.</span>
          <button type="button" className={c("small")} onClick={again}>
            Make a new code
          </button>
        </div>
      )}
      {offer.at === "failed" && (
        <>
          <FormError error={`A code could not be made: ${offer.why}`} />
          <div className={c("row")}>
            <span />
            <button type="button" className={c("small")} onClick={again}>
              Try again
            </button>
          </div>
        </>
      )}
      <p className={c("note")}>
        The code works once, for ten minutes, while this window is open. Treat it like a password:
        whoever uses it becomes you in every chatroom, can add further devices, and cannot be
        taken off again. Keep it off anything public.
      </p>
      <div className={c("actions")}>
        <button type="button" onClick={onClose}>
          Cancel
        </button>
      </div>
    </Modal>
  );
}
