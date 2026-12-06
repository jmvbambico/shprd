// Alerts: the one switch for the desktop's done and needs-you sounds.
//
// `sounds.enabled` is the person's own setting (on unless they turn it off). The
// desktop plays the sounds; this page only reads and writes the switch, and plays
// nothing itself.

import { Row, Switch } from "./rows";
import { SOUNDS_ABOUT, soundsOn } from "./model";
import type { SettingsState } from "./useSettings";

/** The Alerts page. */
export function AlertsPage({ state }: { state: SettingsState }) {
  if (state.settings === null) {
    return <p className="snote">{state.failure === null ? "Reading the settings…" : state.failure}</p>;
  }
  const on = soundsOn(state.settings);
  return (
    <div className="spage" data-page="alerts">
      <h2 className="spage-title">Alerts</h2>
      <Row
        id="sounds"
        title="Sounds"
        about={SOUNDS_ABOUT}
        scopeId="you"
        control={
          <Switch
            label="Sounds"
            on={on}
            disabled={state.writing !== null}
            onToggle={() => void state.write("sounds.enabled", !on, false)}
          />
        }
      />
    </div>
  );
}
