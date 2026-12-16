import { vocab } from "./vocab";
const text = "oldName " + " ".repeat(4096) + "newName";
export default vocab("visible-caret-end", [
  { text, caret: text.length, expected: "1:newName" },
  { text, caret: text.length - 1, expected: "1:newName" },
  { text, caret: 0, expected: "1:oldName" },
]);
