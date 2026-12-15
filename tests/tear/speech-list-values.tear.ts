import { speech } from "./speech";
export default speech("preserve-list-decimals", [
  ["Bullet point apples next item .5 liters", "• apples\n• .5 liters"],
  ["First .5 liters second tea", "1. .5 liters\n2. tea"],
  ["First 0.5 liters second tea", "1. 0.5 liters\n2. tea"],
]);
