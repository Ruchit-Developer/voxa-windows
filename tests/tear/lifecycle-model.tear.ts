import { lifecycle } from "./lifecycle";
// Control bits: verify (1), import (2), unload (4).
export default lifecycle("model-controls", {
  loading: [0, app => app.lifecycleControls(0, false)],
  "local-loaded": [7, app => app.lifecycleControls(1, true)],
  unloaded: [3, app => app.lifecycleControls(1, false)],
  "shared-reloaded": [7, app => app.lifecycleControls(2, true)],
  removed: [1, app => app.lifecycleControls(3, false)],
  failed: [1, app => app.lifecycleControls(4, false)],
});
