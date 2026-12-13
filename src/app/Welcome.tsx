import { useState } from "react";
import { LinkForm } from "../dialogs/LinkForm";
import { useNameForm } from "../dialogs/useNameForm";
import { Icon } from "../ui/Icon";
import { FormError } from "../ui/Modal";
import { c } from "./classes";

/// The first screen: say who you are, or say that you already are someone elsewhere.
export function Welcome() {
  const [linking, setLinking] = useState(false);
  return (
    <div className={c("splash")}>
      <div className={c("welcome")}>
        <div className={c("mark")}>
          <Icon name={linking ? "devices" : "lock"} size={26} />
        </div>
        {linking ? (
          <>
            <h1>Add this device</h1>
            <p>
              On a device where you already use Tincan, open <em>Settings</em>, choose{" "}
              <em>Add a device</em>, and enter the code it shows here. Your name and chatrooms
              follow.
            </p>
            <LinkForm />
            <button type="button" className={c("ghost")} onClick={() => setLinking(false)}>
              I am new here
            </button>
          </>
        ) : (
          <>
            <h1>Welcome to Tincan</h1>
            <p>
              Private chatrooms for you and your friends. There is no server and no account:
              messages and voice go straight between the people in the room.
            </p>
            <FirstName />
            <button type="button" className={c("ghost")} onClick={() => setLinking(true)}>
              I already use Tincan on another device
            </button>
          </>
        )}
      </div>
    </div>
  );
}

function FirstName() {
  const form = useNameForm();
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        if (form.ready) void form.save();
      }}
    >
      <label>
        Your name
        <input
          value={form.name}
          onChange={(e) => form.setName(e.target.value)}
          placeholder="What should your friends see?"
          autoFocus
        />
      </label>
      <FormError error={form.error} />
      <div className={c("actions")}>
        <button className={c("primary")} disabled={!form.ready}>
          Get started
        </button>
      </div>
    </form>
  );
}
