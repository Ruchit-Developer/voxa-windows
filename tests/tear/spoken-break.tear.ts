import { spoken } from "./spoken";
export default spoken("break-before-decimal", [
  ["dose new line .5 liters", "dose\n.5 liters"],
  ["dose new paragraph .25 liters", "dose\n\n.25 liters"],
  ["dose new line. next", "dose\nnext"],
]);
