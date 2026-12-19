import { createRoot } from "react-dom/client";
import { createAgent, registerTools } from "@ui-sdk/react/agent";
import { AppToaster } from "@/components/AppToaster";
import { App } from "./App";
import { follow } from "./server";
import "./page.css";

// An AI agent in the owner's browser can read and change this page as the
// owner does, through WebMCP, where the browser has it. What cannot be
// undone (`data-agent-confirm`) waits for the owner's yes.
registerTools(createAgent(), {
  allow: (step) => !step.confirm || window.confirm(`${step.confirm}. Go on?`),
});

follow();

createRoot(document.getElementById("root")!).render(
  <>
    <App />
    <AppToaster />
  </>,
);
