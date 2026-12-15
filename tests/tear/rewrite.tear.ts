import { validator } from "./validators";

export default validator("rewrite-preserves-balance", "rewrite", [
  { op: "accept", input: "balance is -12", output: "The balance is -12." },
  { op: "reject", input: "balance is -12", output: "The balance is -13." },
  { op: "reject", input: "balance is -12", output: "The balance is 12." },
]);
