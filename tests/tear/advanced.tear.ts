import { edits } from "./advanced";
export default edits("selection-wrappers", [
  ["wrap in quotes", "one\ntwo", "“one\ntwo”"],
  ["wrap in parentheses", "茶", "(茶)"],
  ["wrap in backticks", "a+b", "`a+b`"],
  ["append now", "Call me", "Call me now"],
  ["prepend Please", "call me", "Please call me"],
]);
