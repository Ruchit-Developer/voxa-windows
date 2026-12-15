import { speech } from "./speech";
export default speech("spoken-cleanup", [
  ["Meet Monday, I mean Tuesday", "Meet Tuesday"],
  ["Meet Monday no I mean Tuesday", "Meet Tuesday"],
  ["Send it, scratch that, save it", "save it"],
  ["What I mean is clear.", "What I mean is clear."],
  ["Um, uh, send it, erm, today.", "send it today."],
  ["First buy tea second call Jo", "1. buy tea\n2. call Jo"],
  ["Bullet point apples next item pears", "• apples\n• pears"],
]);
