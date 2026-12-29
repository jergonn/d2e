import { StrictMode } from "react";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";
import App from "./App";
import { revealMainWindow } from "./lib/backend";
import "./styles.css";

const rootElement = document.getElementById("root");
if (!rootElement) {
  throw new Error("index.html is missing the #root element");
}

const root = createRoot(rootElement);
// Commit the dark startup screen synchronously so it is already in the DOM
// when the native window is revealed. Do not wait for requestAnimationFrame:
// WebView2 throttles those while the window is hidden.
flushSync(() => {
  root.render(
    <StrictMode>
      <App />
    </StrictMode>,
  );
});

// The native window starts hidden so WebView2's blank white surface is never
// exposed. Reveal it now that real startup content is mounted.
void revealMainWindow().catch(() => {
  // The Rust-side fallback timer shows the window if IPC is unavailable.
});
