import { caret } from "./caret";
export default caret("lowercase-continuation", true, [
  ["", "The menu includes.", " cake.", "The menu includes"],
  ["", "The menu includes.", " éclairs.", "The menu includes"],
  ["", "The menu includes.", "\néclairs", "The menu includes."],
]);
