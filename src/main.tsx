import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { invoke } from "./api";
import { App } from "./App";
import { Lock } from "./Lock";
import { start } from "./store";
import "./styles.css";

const root = createRoot(document.getElementById("root")!);
// With a password set, the core is not running until it has been given.
void invoke<boolean>("locked")
  .catch(() => false)
  .then((locked) => {
    if (!locked) void start();
    root.render(<StrictMode>{locked ? <Lock /> : <App />}</StrictMode>);
  });
