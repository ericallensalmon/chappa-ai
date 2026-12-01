// App entry point: the multi-terminal shell.
import { App } from "./app";
import { applyAppearance } from "./theme";
import { installTouchGate } from "./touch_gate";

// Tokens first: every stylesheet the app injects reads them.
applyAppearance("dark", "comfortable");

const root = document.getElementById("app")!;
const app = new App({ root });

window.addEventListener("beforeunload", () => app.closeAll());

// The security key gate's prompts and waiting list, and its first-launch
// setup, alongside the app (not before it: the setup waits for the person).
void installTouchGate();
void app.mount();
