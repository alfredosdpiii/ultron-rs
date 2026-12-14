import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { AelHost } from "./AelHost";
import "./index.css";

const rootEl = document.getElementById("root");
if (rootEl) {
  createRoot(rootEl).render(
    <StrictMode>
      <AelHost />
    </StrictMode>,
  );
}
