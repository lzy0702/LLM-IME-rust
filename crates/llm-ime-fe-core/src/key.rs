#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VirtualKey(pub u16);

impl VirtualKey {
    pub const fn is_ascii_upper(self) -> bool {
        self.0 >= b'A' as u16 && self.0 <= b'Z' as u16
    }

    pub const fn is_ascii_digit(self) -> bool {
        self.0 >= b'0' as u16 && self.0 <= b'9' as u16
    }

    pub const fn is_shift(self) -> bool {
        self.0 == VK_SHIFT.0 || self.0 == VK_LSHIFT.0 || self.0 == VK_RSHIFT.0
    }
}

pub const VK_BACK: VirtualKey = VirtualKey(0x08);
pub const VK_RETURN: VirtualKey = VirtualKey(0x0D);
pub const VK_SHIFT: VirtualKey = VirtualKey(0x10);
pub const VK_ESCAPE: VirtualKey = VirtualKey(0x1B);
pub const VK_SPACE: VirtualKey = VirtualKey(0x20);
pub const VK_PRIOR: VirtualKey = VirtualKey(0x21);
pub const VK_NEXT: VirtualKey = VirtualKey(0x22);
pub const VK_LSHIFT: VirtualKey = VirtualKey(0xA0);
pub const VK_RSHIFT: VirtualKey = VirtualKey(0xA1);
pub const VK_OEM_PLUS: VirtualKey = VirtualKey(0xBB);
pub const VK_OEM_COMMA: VirtualKey = VirtualKey(0xBC);
pub const VK_OEM_MINUS: VirtualKey = VirtualKey(0xBD);
pub const VK_OEM_PERIOD: VirtualKey = VirtualKey(0xBE);
pub const VK_OEM_4: VirtualKey = VirtualKey(0xDB);
pub const VK_OEM_6: VirtualKey = VirtualKey(0xDD);
pub const VK_OEM_7: VirtualKey = VirtualKey(0xDE);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyModifiers {
    pub control: bool,
    pub alt: bool,
    pub win: bool,
    pub shift: bool,
    pub character: Option<char>,
}
