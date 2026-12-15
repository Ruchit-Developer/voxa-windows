import { caret } from "./caret";
export default caret("new-line-capital", true, [
  ["Heading.\n", "The plan.", "", "The plan."],
  ["Heading\n", "The plan.", "", "The plan."],
  ["Review ", "The plan.", " today.", "the plan"],
]);
