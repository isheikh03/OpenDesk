//! Check that input injection works on this machine, without a second one.
//!
//!   cargo run -p opendesk-input --example inject_demo
//!
//! After a countdown it moves the pointer to the four corners of the whole
//! desktop, then its centre, then types "opendesk" (no Enter) wherever the
//! keyboard focus is. Click into an empty text editor first.

use std::thread::sleep;
use std::time::Duration;

use opendesk_input::keys::{KEY_D, KEY_E, KEY_K, KEY_N, KEY_O, KEY_P, KEY_S};
use opendesk_input::{create_injector, InputEvent, AXIS_MAX};

fn main() -> anyhow::Result<()> {
    let mut injector = create_injector()?;
    println!("Virtual devices created. Click into an empty text editor now.");
    for n in (1..=5).rev() {
        println!("{n}...");
        sleep(Duration::from_secs(1));
    }

    let corners = [
        ("top left", 0, 0),
        ("top right", AXIS_MAX, 0),
        ("bottom right", AXIS_MAX, AXIS_MAX),
        ("bottom left", 0, AXIS_MAX),
        ("centre", AXIS_MAX / 2, AXIS_MAX / 2),
    ];
    for (name, x, y) in corners {
        println!("pointer: {name} of the desktop");
        injector.inject(InputEvent::MouseMove { x, y })?;
        sleep(Duration::from_secs(1));
    }

    println!("typing: opendesk");
    for code in [KEY_O, KEY_P, KEY_E, KEY_N, KEY_D, KEY_E, KEY_S, KEY_K] {
        injector.inject(InputEvent::Key {
            code,
            pressed: true,
        })?;
        sleep(Duration::from_millis(30));
        injector.inject(InputEvent::Key {
            code,
            pressed: false,
        })?;
        sleep(Duration::from_millis(30));
    }
    println!("done");
    Ok(())
}
