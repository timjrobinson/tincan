import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
// Stylesheets, in the order they apply. It matters where two rules are equally specific:
// what is shared first, then the shared pieces, then each part of the app. Listed here,
// ahead of the components, because a stylesheet takes its place where it is first
// imported.
import "./styles/index.css";
import "./ui/ui.module.css";
import "./app/app.module.css";
import "./sidebar/sidebar.module.css";
import "./chat/chat.module.css";
import "./members/members.module.css";
import "./dialogs/dialogs.module.css";
import "./stream/stream.module.css";
import { Boot } from "./app/Boot";

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <Boot />
  </StrictMode>,
);
