import { presses } from "./shortcuts";
// Deliver a backlog in one burst. The actual releases were gap ms apart.
export default presses("queued-double-tap", [250, 380, 500, 1000].map(gap =>
  ({ key: 19, style: 2, repeats: 0, gap, count: gap <= 380 ? 1 : 0 })));
