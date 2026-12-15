import { vocab } from "./vocab";
const terms = Array.from({ length: 70 }, (_, i) => "useName" + i);
export default vocab("visible-term-limits", [
  { text: terms.join(" "), expected: "1:" + terms.slice(0, 64).join(" ") },
  { text: "useState plain useState user_id", expected: "1:useState user_id" },
  ...["off", "copy", "secure", "clean"].map(policy => ({ text: "useState", policy, expected: "0:" })),
]);
