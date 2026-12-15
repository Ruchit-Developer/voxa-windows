import { presses } from "./shortcuts";
export default presses("one-action-per-press", [19, 13, 4].flatMap(key =>
  [0, 1, 2].map(repeats => ({ key, style: 1, repeats, gap: 0, count: 1 }))));
