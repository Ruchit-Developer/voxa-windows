import { activity } from "./activity";
const queries = ["", "SKY", "CLOUDS", "missing"];
export default activity("search-saved-text-only", [0,1,2,3,4,5,6,7], (s, i) => {
  const raw = i >> 2, q = i % 4;
  return s.activitySearch(raw, Buffer.from(queries[q] + "\0")) === (q < 2 || (q === 2 && raw === 1));
});
