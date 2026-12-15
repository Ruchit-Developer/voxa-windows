import { bindings } from "./shortcuts";
export default bindings("distinct-shortcuts", [
  [[0, 1, 3], true], [[1, 101, 201], true], [[28, 128, 328], true],
  [[1, 1, 2], false], [[1, 2, 1], false], [[0, 3, 3], false],
  [[1, 0, 2], false], [[1, 2, 0], false], [[0, 1], false],
  [[0, 1, 3, 4], false], [[0, 1, "3"], false], [[-1, 1, 3], false],
  [[29, 1, 3], false], [[0, 100, 3], false], [[0, 1, 329], false],
]);
