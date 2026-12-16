import { spoken } from "./spoken";
export default spoken("symbol-before-decimal", [".5", "0.5", "2.75"].map(n =>
  [`amount colon ${n} liters`, `amount: ${n} liters`]));
