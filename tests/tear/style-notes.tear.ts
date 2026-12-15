import { styles } from "./styles";
export default styles("preserve-nested-list", ["", "  ", "\t"].map(indent => {
  const list = "• Groceries\n" + indent + "• Tea";
  return ["Notes", list, list];
}));
