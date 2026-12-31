import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { BrowserRouter } from "react-router";

import { followSignOut } from "./api/client";
import { App } from "./App";
import "./index.css";

followSignOut();

const root = document.getElementById("root");
if (root) {
  createRoot(root).render(
    <StrictMode>
      {/* A box that is ticked to filter a list must show it at once: as a
          transition, the address would change a moment after the press. */}
      <BrowserRouter useTransitions={false}>
        <App />
      </BrowserRouter>
    </StrictMode>,
  );
}
