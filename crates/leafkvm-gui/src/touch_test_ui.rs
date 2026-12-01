// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

use color_eyre::eyre;
use slint::ComponentHandle as _;

pub fn run_touch_test() -> Result<(), eyre::Error> {
    let ui = crate::main_ui::TouchTestWindow::new()?;
    ui.run()?;

    Ok(())
}
