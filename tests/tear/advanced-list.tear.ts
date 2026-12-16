import { edits } from "./advanced";
export default edits("list-numeric-commas", [
  ["bullet list", "$1,200, tea", "• $1,200\n• tea"],
  ["numbered list", "tea, milk", "1. tea\n2. milk"],
  ["remove bullets", "•\tTea\n2)\tMilk", "Tea\nMilk"],
]);
