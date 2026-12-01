// Standalone protocol test/debug panel (ported from the old test-ui/
// project). Registered at /test-ui in the device router in
// src/main.tsx, deliberately outside the `devices.$id` layout: it manages
// its own connection through @/api's connect() and must work with none of
// the product app's stores, providers or auth wiring.
//
// The `.testui` wrapper is the styling scope — the panel keeps its plain
// CSS (src/components/testui/testui.css), every rule of which is nested
// under this class so nothing bleeds into the tailwind-styled app.

import TestPanel from "@/components/testui/TestPanel";

export default function TestUiRoute() {
  return (
    <div className="testui">
      <TestPanel />
    </div>
  );
}
