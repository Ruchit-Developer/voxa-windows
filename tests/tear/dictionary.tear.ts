import { rulesTest } from "./rules";

export default rulesTest("dictionary-ignores-case", "dictionary",
  ["straße => road", "Straße => street"],
  ["straße", "Straße", "STRASSE"]);
