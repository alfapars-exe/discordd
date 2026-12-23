import { createRoot } from "react-dom/client";
import { i18nReady } from "./i18n";
import "./styles/globals.css";
import "./styles/voice-overlay.css";
import VoiceOverlayApp from "./components/voice/VoiceOverlayApp";
import { SHELL_REDESIGN } from "./utils/uiRedesign";

// The overlay window has its own entry, so it picks up the redesign skin here.
document.documentElement.classList.toggle("ui-redesign", SHELL_REDESIGN);

void i18nReady.then(ready => { if (ready) createRoot(document.getElementById("root")!).render(<VoiceOverlayApp />); });
