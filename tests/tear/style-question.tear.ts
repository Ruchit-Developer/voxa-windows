import { styles } from "./styles";
export default styles("casual-decimal-question", ["2.5", "2", "12.75"].map(amount =>
  ["Casual", `Can you send ${amount} liters.`, `Can you send ${amount} liters?`]));
