import { caret } from "./caret";
export default caret("caret-spacing", false, [
  ["one", "two", "three", " two "],
  ["one ", "two", " three", "two"],
  ["(", "two", ")", "two"],
  ["one", "data.csv", "three", "data.csv"],
]);
