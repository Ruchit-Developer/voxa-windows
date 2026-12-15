import { settings } from "./settings";
export default settings("stored-mode-precedence", "mode", [
  [{ defaultMode: 3, appModes: { editor: 4 }, siteModes: { "example.org": 2 } }, "2"],
  [{ defaultMode: 3, appModes: { editor: "removed" } }, "3"],
  [{ defaultMode: 3, appModes: { editor: 4 }, siteModes: { "example.org": "removed" } }, "4"],
  [{ defaultMode: "flow", workflows: { flow: { base: 5 } } }, "5"],
]);
