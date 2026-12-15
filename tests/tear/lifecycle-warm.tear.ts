import { lifecycle } from "./lifecycle";
export default lifecycle("warm-only-stamped-input", {
  unstamped: [2, app => app.lifecycleOpens(0)],
  stamped: [1, app => app.lifecycleOpens(1)],
  "meter-then-empty": [2, app => app.lifecycleOpens(2)],
});
