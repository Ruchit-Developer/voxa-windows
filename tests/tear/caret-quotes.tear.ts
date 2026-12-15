import { caret } from "./caret";
export default caret("quoted-phrase-spacing", false, [
  ["Say", "hello", "again", " hello "],
  ["Say", "“hello”", "again", " “hello” "],
  ["Say ", "“hello”", " again", "“hello”"],
]);
