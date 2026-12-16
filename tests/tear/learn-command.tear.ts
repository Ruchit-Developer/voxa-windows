import { settings } from "./settings";
const saved = { learned: "Sarah => Sara\nJon => John", input: "Sarah and Jon" };
export default settings("learn-update", "learn", [
  [{ ...saved, command: "SARAH as S A R R A" }, "saved|Sarra and John"],
  [{ ...saved, command: "Sarah, as S A R R A" }, "saved|Sarra and John"],
  [{ ...saved, command: "Sarah as S-A-R-A" }, "saved|Sara and John"],
  [{ ...saved, command: "Sarah as " }, "rejected|Sara and John"],
  [{ ...saved, command: "Sarah as A as B" }, "rejected|Sara and John"],
]);
