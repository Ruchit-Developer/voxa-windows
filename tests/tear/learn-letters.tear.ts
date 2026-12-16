import { settings } from "./settings";
export default settings("learn-accented-letters", "learn", [
  [{ command: "Jose as J O S É", input: "Jose" }, "saved|José"],
  [{ command: "Rene as R-E-N-É", input: "Rene" }, "saved|René"],
  [{ command: "Andre as A N D R E", input: "Andre" }, "saved|Andre"],
]);
