/**
 * Runs on every page, ahead of the page's own script: keeps share links out of error reports. The
 * layout initialises Sentry in a deferred inline module, and module scripts run in document order,
 * so the scrub is registered right after init, before any page code can throw.
 * @module
 */

import { keepShareLinksOutOfReports } from "./lib/reports.ts";

keepShareLinksOutOfReports();
