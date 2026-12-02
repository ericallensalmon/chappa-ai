// App entry point: the multi-terminal shell.
import { App } from "./app";
import { settingsStore } from "./settings";
import { Appearance, tauriTerminalSink, themeCatalog } from "./appearance";
import { installTouchGate } from "./touch_gate";

// Tokens first: every stylesheet the app injects reads them. Dark until the
// stored settings and the theme files arrive, then whatever they say, live on
// every change (a setting, a saved theme file, the OS light/dark switch).
const appearance = new Appearance(window, tauriTerminalSink);
appearance.set("dark", "comfortable");
settingsStore.subscribe((s) => appearance.set(s.theme, s.density, s.themeName));
themeCatalog.subscribe((c) => appearance.setCatalog(c));
void themeCatalog.start();

const root = document.getElementById("app")!;
const app = new App({ root });

window.addEventListener("beforeunload", () => app.closeAll());

// The security key gate's prompts and waiting list, and its first-launch
// setup, alongside the app (not before it: the setup waits for the person).
void installTouchGate();
void app.mount();
