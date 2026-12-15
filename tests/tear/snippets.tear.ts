import { rulesTest } from "./rules";

export default rulesTest("snippet-trailing-punctuation", "snippets",
  [".NET => dotnet", ".NET => framework"],
  [".NET", ".NET."]);
