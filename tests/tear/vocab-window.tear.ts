import { vocab } from "./vocab";
export default vocab("whole-visible-identifiers", [
  { text: " ".repeat(4088) + "renderViewNow", caret: 0, expected: "1:" },
  { text: "renderViewNow" + " ".repeat(4088), expected: "1:" },
  { text: " ".repeat(4088) + "useState", expected: "1:useState" },
]);
