import { speech } from "./speech";
export default speech("replace-whole-quantity", ["2.5", "2", "12.75"].map(old =>
  [`Send ${old}, I mean 3 liters`, "Send 3 liters"]));
