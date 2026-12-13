// Which dialog is open. Kept apart from both the app shell (which shows it) and the
// features (which ask for one), so neither has to import the other.

import { createContext, useContext } from "react";
import type { ChannelKind } from "../api/types";

export type Dialog =
  | { kind: "add" }
  | { kind: "invite"; room: string; fresh?: boolean }
  | { kind: "settings" }
  | { kind: "device" }
  | { kind: "channel"; room: string; channelKind: ChannelKind }
  | { kind: "leave"; room: string }
  | { kind: "remove"; room: string; member: string; name: string };

export const DialogContext = createContext<(d: Dialog | null) => void>(() => {});
/// Opens a dialog, or with null closes the one that is open.
export const useDialog = () => useContext(DialogContext);
