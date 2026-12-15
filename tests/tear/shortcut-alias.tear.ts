import { bindings } from "./shortcuts";
// Different stored numbers can still select the same Carbon key after conversion.
export default bindings("no-shortcut-alias", [
  [[0, 1, 1.5], false], [[101.25, 101, 3], false], [[0, 1, 101], true],
]);
