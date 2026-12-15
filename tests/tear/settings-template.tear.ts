import { settings } from "./settings";
export default settings("single-workflow-insertion", "template", [
  [{ rules: "blue => green", format: "Update\n{text}" }, "Update\nGreen sky."],
  [{ format: "missing" }, "Blue sky."],
  [{ format: "{text}{text}" }, "Blue sky."],
]);
