import { clipboard } from "./clipboard";
export default clipboard("restore-rich-clipboard", {
  paste: "sent 2 old", later: "sent 2 new", failed: "clipboard 0 old", copy: "copied 0 paste",
});
