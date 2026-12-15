import { validator } from "./validators";

export default validator("polish-preserves-decimal", "polish", [
  { op: "accept", input: "add .5 liters", output: "Add .5 liters." },
  { op: "reject", input: "add .5 liters", output: "Add 5 liters." },
]);
