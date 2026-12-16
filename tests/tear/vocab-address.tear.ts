import { vocab } from "./vocab";
export default vocab("exclude-address-fragments", [
  { text: "useState+alerts@example.org renderView", expected: "1:renderView" },
  { text: "user_id@example.org renderView", expected: "1:renderView" },
  { text: "useState renderView", expected: "1:useState renderView" },
]);
