// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]

use std::path::Path;
use systemd_notifications::is_abstract;

#[test]
fn is_abstract_distinguishes_at_prefix_sockets() {
    // Arrange & Act & Assert
    assert!(is_abstract(Path::new("@sigmaos-notify")));
    assert!(!is_abstract(Path::new("/run/systemd/notify")));
}
