import { caret } from "./caret";
export default caret("keep-abbreviation-period", true, [
  ["", "We moved to Boston.", " last year.", "We moved to Boston"],
  ["", "We moved to the U.S.", " last year.", "We moved to the U.S."],
  ["", "We moved to the U.S.", "", "We moved to the U.S."],
]);
