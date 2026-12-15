import { lifecycle } from "./lifecycle";
export default lifecycle("next-mic-selection", {
  unchanged: [1, app => Number(app.lifecycleSwitch(0))],
  "switch-idle": [1, app => Number(app.lifecycleSwitch(1))],
  "switch-recording": [1, app => Number(app.lifecycleSwitch(2))],
});
