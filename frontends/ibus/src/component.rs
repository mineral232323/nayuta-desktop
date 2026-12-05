//! IBus component descriptor.
//!
//! `data/nayuta.xml` is the file installed into `/usr/share/ibus/component/`; `--xml` prints the
//! very same text so the two can never drift.

/// The component XML, identical to `data/nayuta.xml`.
pub const XML: &str = include_str!("../data/nayuta.xml");

/// Bus name the engine owns (`org.freedesktop.IBus.<engine name>`).
pub const ENGINE_BUS_NAME: &str = "org.freedesktop.IBus.nayuta";

/// Engine name advertised in [`XML`].
pub const ENGINE_NAME: &str = "nayuta";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_descriptor_names_the_engine_and_its_exec() {
        assert!(XML.contains("<name>org.freedesktop.IBus.Nayuta</name>"));
        assert!(XML.contains("<exec>ibus-engine-nayuta --ibus</exec>"));
        assert!(XML.contains("<name>nayuta</name>"));
        assert!(XML.contains("<language>ja</language>"));
        assert!(ENGINE_BUS_NAME.ends_with(ENGINE_NAME));
        assert!(XML.ends_with("</component>\n"));
    }
}
