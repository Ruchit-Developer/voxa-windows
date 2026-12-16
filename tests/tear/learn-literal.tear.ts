import { settings } from "./settings";
export default settings("learn-leading-dot", "learn", [
  [{ command: "dotnet as .NET", input: "Use dotnet" }, "saved|Use .NET"],
  [{ command: "config as .env", input: "Open config" }, "saved|Open .env"],
  [{ command: ".net as dotnet", input: "net .net" }, "saved|net dotnet"],
]);
