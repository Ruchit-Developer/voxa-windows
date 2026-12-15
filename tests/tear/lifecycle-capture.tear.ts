import { lifecycle } from "./lifecycle";
export default lifecycle("capture-isolation", {
  regular: [2, app => app.lifecycleCapture(false)],
  concurrent: [2, app => app.lifecycleCapture(true)],
});
