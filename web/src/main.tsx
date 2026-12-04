import { I18nProvider } from "@accessmod/ui/i18n";
import { ThemeProvider } from "@accessmod/ui/theme";
import { TooltipProvider } from "@accessmod/ui/ui/tooltip";
import { QueryClientProvider } from "@tanstack/react-query";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "./styles.css";
import { api } from "./api/client";
import { keys, queryClient } from "./api/queries";
import { App } from "./app/App";
import { formatRoute, HOME } from "./app/route";
import { startProject } from "./state/start";

const root = document.getElementById("root");
if (!root) throw new Error("#root missing");

/**
 * A URL naming no screen opens the default project (else the demo): decided
 * once, before the first render, so no effect moves the user later. The
 * listing is loaded first in any case: a project the URL names that does not
 * open is never asked for (`openProject`).
 */
async function openStartProject() {
  try {
    const listing = queryClient.fetchQuery({ queryKey: keys.projects, queryFn: api.projects });
    if (window.location.hash !== "") {
      await listing;
      return;
    }
    const [projects, settings] = await Promise.all([listing, queryClient.fetchQuery({ queryKey: keys.settings, queryFn: api.settings })]);
    const slug = startProject(projects.projects, settings);
    if (slug !== null) window.history.replaceState(null, "", formatRoute({ ...HOME, project: slug }));
  } catch {
    // The home screen; its queries report the error.
  }
}

void openStartProject().then(() =>
  createRoot(root).render(
    <StrictMode>
      <ThemeProvider>
        <I18nProvider>
          <TooltipProvider>
            <QueryClientProvider client={queryClient}>
              <App />
            </QueryClientProvider>
          </TooltipProvider>
        </I18nProvider>
      </ThemeProvider>
    </StrictMode>,
  ),
);
