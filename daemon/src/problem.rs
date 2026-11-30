//! What can go wrong, in the words the app knows.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// No connection to Home Assistant, or it broke.
    Offline,
    /// The certificate is not one to trust; also when the clock is wrong.
    Certificate,
    /// Home Assistant ended the sign-in.
    SignedOut,
    /// Home Assistant refuses this user.
    Denied,
    /// Nothing that could be understood was said.
    NoSpeech,
    /// Home Assistant takes too long.
    Timeout,
    /// The watch does not record.
    Microphone,
    /// The app did not show up, or went away while it was recorded.
    NoWindow,
    /// Home Assistant says that it failed.
    Assist,
    /// What came is not what Home Assistant sends.
    Protocol,
    /// There is no Wi-Fi to sign in over.
    NoWifi,
    /// Files of the watch cannot be written or read.
    Storage,
}

impl Problem {
    pub fn code(self) -> &'static str {
        match self {
            Self::Offline => "offline",
            Self::Certificate => "certificate",
            Self::SignedOut => "signed_out",
            Self::Denied => "denied",
            Self::NoSpeech => "no_speech",
            Self::Timeout => "timeout",
            Self::Microphone => "microphone",
            Self::NoWindow => "no_window",
            Self::Assist => "assist",
            Self::Protocol => "protocol",
            Self::NoWifi => "no_wifi",
            Self::Storage => "storage",
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for Problem {}
