import { settings } from "./settings";
export default settings("saved-language", "language", [
  [{ speechModel: 0, speechLanguage: "es" }, "en"],
  [{ speechModel: 1, speechLanguage: "es" }, "es"],
  [{ speechModel: 2, speechLanguage: "" }, ""],
  [{ speechModel: 2, speechLanguage: "unknown" }, ""],
]);
