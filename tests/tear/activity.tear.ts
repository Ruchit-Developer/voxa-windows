import { activity } from "./activity";
export default activity("dictation-totals-and-raw", [0,1,2,3], (s, flags) =>
  s.activityTotals(flags & 1, flags >> 1) === (flags & 1 ? 2 + (flags >> 1) : 0));
