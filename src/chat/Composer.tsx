import { useEffect, useImperativeHandle, useLayoutEffect, useRef, useState, type Ref } from "react";
import { errorText } from "../api/core";
import { clip, MAX_ATTACHMENTS, MAX_TEXT_LEN } from "../limits";
import { run, toast } from "../state";
import { Icon } from "../ui/Icon";
import { prepareImage, type Outgoing } from "./prepare";
import { c } from "./classes";

export type ComposerHandle = {
  /// Adds files to the message being written here: picked, pasted or dropped.
  attach(files: Iterable<Blob>): void;
};

/// Where a message is written. One per channel (the parent gives it the channel as its
/// `key`), and everything about the draft lives and dies with it: the words, the pictures
/// being got ready, their previews. Nothing of a draft can turn up in another channel.
export function Composer({
  room,
  channel,
  name,
  ref,
}: {
  room: string;
  channel: number;
  name: string;
  ref?: Ref<ComposerHandle>;
}) {
  const [text, setText] = useState("");
  const [images, setImages] = useState<Outgoing[]>([]);
  const [busy, setBusy] = useState(false);
  const field = useRef<HTMLTextAreaElement>(null);
  const picker = useRef<HTMLInputElement>(null);
  /// The draft as it stands, for code that runs after an `await`.
  const draft = useRef<{ alive: boolean; images: Outgoing[] }>({ alive: true, images: [] });
  useEffect(() => {
    draft.current.images = images;
  }, [images]);
  useEffect(() => {
    const d = draft.current;
    d.alive = true;
    // Not on a phone: it would open the keyboard over the conversation.
    if (window.matchMedia("(pointer: fine)").matches) field.current?.focus();
    return () => {
      d.alive = false;
      d.images.forEach((i) => URL.revokeObjectURL(i.preview));
    };
  }, []);
  useLayoutEffect(() => {
    const el = field.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 200)}px`;
  }, [text]);

  const attach = async (files: Iterable<Blob>) => {
    const d = draft.current;
    let full = false;
    for (const file of files) {
      if (!file.type.startsWith("image/")) {
        toast("Only images can be sent for now");
        continue;
      }
      let image: Outgoing;
      try {
        image = await prepareImage(file);
      } catch (err) {
        toast(errorText(err));
        continue;
      }
      // The draft it was for is gone, or has all it can take.
      if (!d.alive || d.images.length >= MAX_ATTACHMENTS) {
        URL.revokeObjectURL(image.preview);
        full ||= d.alive;
        continue;
      }
      d.images = [...d.images, image];
      setImages(d.images);
    }
    if (full) toast(`${MAX_ATTACHMENTS} pictures at most go in one message`, "info");
    if (d.alive) field.current?.focus();
  };
  useImperativeHandle(ref, () => ({ attach: (files) => void attach(files) }));

  const discard = (image: Outgoing) => {
    URL.revokeObjectURL(image.preview);
    draft.current.images = draft.current.images.filter((i) => i !== image);
    setImages(draft.current.images);
  };
  /// Puts back words that did not go out, ahead of anything typed since.
  const giveBack = (words: string) => {
    if (words && draft.current.alive) setText((now) => (now ? `${words}\n${now}` : words));
  };

  const send = async () => {
    const body = text.trim();
    if (busy || (!body && !images.length)) return;
    setText("");
    if (!images.length) {
      const sent = await run("send_message", { room, channel, text: body });
      if (!sent.ok) giveBack(body);
    } else {
      // The words go with the first picture. Nothing else is sent meanwhile.
      setBusy(true);
      let caption = body;
      for (const image of images) {
        const { data, width, height, thumb } = image;
        const sent = await run("send_image", { room, channel, data, width, height, thumb, text: caption });
        if (!sent.ok) {
          // What is left stays attached, to try again.
          giveBack(caption);
          break;
        }
        caption = "";
        if (draft.current.alive) discard(image);
        else URL.revokeObjectURL(image.preview);
      }
    }
    if (draft.current.alive) setBusy(false);
  };

  return (
    <form
      className={c("composer")}
      onSubmit={(e) => {
        e.preventDefault();
        void send();
      }}
    >
      {images.length > 0 && (
        <div className={c("attachments")}>
          {images.map((image) => (
            <div key={image.preview} className={c("attachment")}>
              <img src={image.preview} alt="" />
              <button
                type="button"
                className={c("icon-btn small")}
                onClick={() => discard(image)}
                aria-label="Remove image"
                data-tip="Remove image"
                disabled={busy}
              >
                <Icon name="x" size={13} />
              </button>
            </div>
          ))}
        </div>
      )}
      <div className={c("composer-row")}>
        <input
          ref={picker}
          type="file"
          accept="image/*"
          multiple
          hidden
          onChange={(e) => {
            void attach(Array.from(e.target.files ?? []));
            e.target.value = "";
          }}
        />
        <button
          type="button"
          className={c("ghost icon-btn attach")}
          onClick={() => picker.current?.click()}
          aria-label="Add an image"
          data-tip="Add an image"
        >
          <Icon name="image" />
        </button>
        <textarea
          ref={field}
          rows={1}
          value={text}
          placeholder={images.length ? "Add a caption" : `Message #${name}`}
          aria-label={`Message #${name}`}
          onChange={(e) => setText(clip(e.target.value, MAX_TEXT_LEN))}
          onPaste={(e) => {
            const files = Array.from(e.clipboardData.files).filter((f) => f.type.startsWith("image/"));
            if (!files.length) return;
            e.preventDefault();
            void attach(files);
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault();
              void send();
            }
          }}
        />
        <button
          className={c("ghost icon-btn")}
          disabled={busy || (!text.trim() && !images.length)}
          aria-label="Send"
          data-tip="Send"
        >
          <Icon name="send" />
        </button>
      </div>
    </form>
  );
}
