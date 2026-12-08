//! The device table the official PredatorSense ships with its lighting
//! service, as data.
//!
//! Source: `AgentService/driver/RGBDevice.ini` of PredatorSense 5.1.526 (and
//! 5.0.1463, which carries 21 of the 52 entries; `in_v5_0` marks them). The
//! official software opens the HID interface of the listed VID/PID whose
//! usage page equals `usage_page`, then hands it to the named driver DLL.
//!
//! Two more entries of the INI, `EC\ACPI1` and `EC\ACPI2`, name the
//! `AcerECKeyboardController` and `AcerECLightbarController` drivers and have
//! no USB id; they are not part of this table.
//!
//! This is a reference table. Nothing in the application is driven by it yet:
//! the Chicony, Sunrex and Darfon backends keep their own, narrower, gates.
//! Note that it lists two Chicony ids the backends do not know about
//! (`04F2:011A` and `04F2:0119`), served by the same driver and usage page as
//! `04F2:0117`; whether they use the same reports on real hardware is
//! unverified.

/// The driver DLL the official software loads for an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Driver {
    /// `AcerUSBController.dll`: Chicony keyboard (global, keyboard, light bar).
    AcerUsb,
    /// `SunrexUSBKeyboard.dll`.
    SunrexKeyboard,
    /// `DarfonUSBController.dll`: cover logo.
    DarfonLogo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub vendor: u16,
    pub product: u16,
    pub driver: Driver,
    /// The vendor usage page of the interface the driver talks to.
    pub usage_page: u16,
    /// Whether PredatorSense 5.0.1463 already listed it.
    pub in_v5_0: bool,
}

/// All 50 USB entries, in the INI's order.
pub const TABLE: [Entry; 50] = [
    Entry {
        vendor: 0x04F2,
        product: 0x0117,
        driver: Driver::AcerUsb,
        usage_page: 0xFF02,
        in_v5_0: true,
    },
    Entry {
        vendor: 0x04F2,
        product: 0x011A,
        driver: Driver::AcerUsb,
        usage_page: 0xFF02,
        in_v5_0: true,
    },
    Entry {
        vendor: 0x04F2,
        product: 0x0119,
        driver: Driver::AcerUsb,
        usage_page: 0xFF02,
        in_v5_0: true,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x766D,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: true,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x766A,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: true,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x766B,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: true,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x766C,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: true,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x766E,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: true,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x666A,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: true,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x666B,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: true,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x666C,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: true,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x666D,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: true,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x666E,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: true,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x866A,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: true,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x866B,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: true,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x866C,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: true,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x866D,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: true,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x866E,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: true,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x667A,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x667B,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x667C,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x667D,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x667E,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x867A,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x867B,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x867C,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x867D,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x867E,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x767A,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x767B,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x767C,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x767D,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x767E,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x668A,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x668B,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x668C,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x668D,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x668E,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x868A,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x868B,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x868C,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x868D,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x05AF,
        product: 0x868E,
        driver: Driver::SunrexKeyboard,
        usage_page: 0xFF02,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x0D62,
        product: 0xBA51,
        driver: Driver::DarfonLogo,
        usage_page: 0xFF01,
        in_v5_0: true,
    },
    Entry {
        vendor: 0x0D62,
        product: 0xA00A,
        driver: Driver::DarfonLogo,
        usage_page: 0xFF01,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x0D62,
        product: 0xA01A,
        driver: Driver::DarfonLogo,
        usage_page: 0xFF01,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x0D62,
        product: 0xA20A,
        driver: Driver::DarfonLogo,
        usage_page: 0xFF01,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x0D62,
        product: 0xA21A,
        driver: Driver::DarfonLogo,
        usage_page: 0xFF01,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x0D62,
        product: 0xA54A,
        driver: Driver::DarfonLogo,
        usage_page: 0xFF01,
        in_v5_0: false,
    },
    Entry {
        vendor: 0x0D62,
        product: 0xA55A,
        driver: Driver::DarfonLogo,
        usage_page: 0xFF01,
        in_v5_0: false,
    },
];

/// The entry for a vendor/product pair, if the official software lists it.
pub fn find(vendor: u16, product: u16) -> Option<&'static Entry> {
    TABLE
        .iter()
        .find(|entry| entry.vendor == vendor && entry.product == product)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_has_the_fifty_usb_entries_of_the_ini() {
        assert_eq!(TABLE.len(), 50);
        let count = |driver| TABLE.iter().filter(|e| e.driver == driver).count();
        assert_eq!(count(Driver::AcerUsb), 3);
        assert_eq!(count(Driver::SunrexKeyboard), 40);
        assert_eq!(count(Driver::DarfonLogo), 7);
    }

    #[test]
    fn no_pair_is_listed_twice() {
        let mut pairs: Vec<(u16, u16)> = TABLE.iter().map(|e| (e.vendor, e.product)).collect();
        pairs.sort_unstable();
        pairs.dedup();
        assert_eq!(pairs.len(), TABLE.len());
    }

    #[test]
    fn usage_pages_follow_the_driver() {
        for entry in TABLE {
            let expected = match entry.driver {
                Driver::DarfonLogo => 0xFF01,
                _ => 0xFF02,
            };
            assert_eq!(
                entry.usage_page, expected,
                "{:04X}:{:04X}",
                entry.vendor, entry.product
            );
        }
    }

    #[test]
    fn the_chicony_ids_include_the_two_the_backends_do_not_know() {
        for product in [0x0117, 0x011A, 0x0119] {
            let entry = find(0x04F2, product).expect("listed");
            assert_eq!(entry.driver, Driver::AcerUsb);
            assert!(entry.in_v5_0);
        }
        assert!(find(0x04F2, 0x0118).is_none());
    }

    #[test]
    fn the_pt14_51_keyboard_is_a_sunrex_listed_since_v5_0() {
        let entry = find(0x05AF, 0x766D).expect("listed");
        assert_eq!(entry.driver, Driver::SunrexKeyboard);
        assert!(entry.in_v5_0);
    }

    #[test]
    fn the_2025_and_later_ids_are_new_in_v5_1() {
        assert!(!find(0x05AF, 0x767A).unwrap().in_v5_0);
        assert!(!find(0x0D62, 0xA54A).unwrap().in_v5_0);
        assert!(find(0x0D62, 0xBA51).unwrap().in_v5_0);
        assert_eq!(TABLE.iter().filter(|e| e.in_v5_0).count(), 19);
    }

    #[test]
    fn unknown_pairs_are_not_invented() {
        assert!(find(0x1025, 0x174B).is_none());
        assert!(find(0x0CF2, 0x5130).is_none());
    }
}
