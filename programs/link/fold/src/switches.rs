//! The settings of the passes that run on a linked module: the switches a link turns off or on, and the limits
//! it sets.
//!
//! A setting of the link program is written `link.<name>=<value>`. There are two kinds:
//!
//! - A switch, `link.<name>=off` or `link.<name>=on`, turns one pass, or one separable part of a pass, off or on
//!   alone. A switch a link does not name is as the list below says: on, unless its line ends in `off`.
//! - A limit, `link.<name>=<number>`, sets one number a pass decides by (a size a callee may have, how much a
//!   caller may grow). A limit a link does not name has the value in the list below.
//!
//! On a build a setting is written `-C llvm-args=link.<name>=<value>`; the word is part of the crate's options,
//! which the link's input names, so a module is never answered for a link that asked for another setting. A link
//! that names none runs as every link before the settings existed.
//!
//! A third kind is not in the lists: `link.profile=<word>` gives the link what ran when the program was last
//! measured (`profile.rs`), and the `inline_hot_` and `inline_cold_` limits say what the inliner makes of it.
//!
//! To add a switch, add one line to the first list below and ask [`Switches::on`] where the pass or the part
//! runs. To add a limit, add one line to the second list and ask [`Switches::limit`] where the pass decides. A
//! setting that is in neither list fails the link, as does a value its kind does not take: a misspelt setting must
//! never leave its pass quietly as it was.

/// The two values a switch takes.
const ON: &str = "on";
const OFF: &str = "off";

/// Whether a switch is on in a link that does not name it: yes, unless its line in the list ends in `off`.
macro_rules! on_unless_named {
    () => {
        true
    };
    (off) => {
        false
    };
}

macro_rules! switches {
    ($($(#[$doc:meta])* $switch:ident => $name:literal $($default:ident)?,)*) => {
        /// One pass, or one separable part of a pass, that a link can turn off or on alone.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Switch {
            $($(#[$doc])* $switch,)*
        }

        impl Switch {
            /// Every switch, in the order of the list.
            const ALL: &'static [Switch] = &[$(Switch::$switch,)*];

            /// The name a link sets the switch by: the setting `link.<name>=off` or `link.<name>=on`.
            #[must_use]
            pub const fn name(self) -> &'static str {
                match self {
                    $(Switch::$switch => $name,)*
                }
            }

            /// Whether the switch is on in a link that does not name it.
            const fn on_unless_named(self) -> bool {
                match self {
                    $(Switch::$switch => on_unless_named!($($default)?),)*
                }
            }
        }
    };
}

macro_rules! limits {
    ($($(#[$doc:meta])* $limit:ident => $name:literal = $default:literal,)*) => {
        /// One number a pass decides by, that a link can set.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Limit {
            $($(#[$doc])* $limit,)*
        }

        impl Limit {
            /// Every limit, in the order of the list.
            const ALL: &'static [Limit] = &[$(Limit::$limit,)*];

            /// The name a link sets the limit by: the setting `link.<name>=<number>`.
            #[must_use]
            pub const fn name(self) -> &'static str {
                match self {
                    $(Limit::$limit => $name,)*
                }
            }

            /// The limit's value in a link that does not name it.
            #[must_use]
            pub const fn unless_named(self) -> usize {
                match self {
                    $(Limit::$limit => $default,)*
                }
            }
        }
    };
}

switches! {
    /// Identical functions folded into one. With it off every function is kept, and the module is still written
    /// with its numbers at their shortest.
    Fold => "fold",
    /// Functions in table slots fold like any other: each slot keeps its place and takes the survivor, so function
    /// pointers compare as before. With it off a function in a table slot is kept as itself, and only copies that
    /// nothing points to fold into it.
    FoldSlots => "fold_slots",
    /// A `call_indirect` whose table slot is a constant (`i32.const`, or a word of `.rodata`) made a direct `call`
    /// before the first fold (`direct.rs`), when nothing can change the table and the slot's function has the call's
    /// type. It takes 0.3 to 0.55% off the workloads' instructions.
    DirectCalls => "direct_calls",
    /// Small callees taken into their callers across units (`inline.rs`), and the fold that follows it.
    Inline => "inline",
    /// Blocks nothing branches to unwrapped, last (`blocks.rs`): the `block` and its `end` go. Size only: neither
    /// costs fuel.
    UnwrapBlocks => "unwrap_blocks",
}

limits! {
    /// The inliner across units (`inline.rs`): a callee of at most this many code bytes is taken at every call.
    InlineTinyBytes => "inline_tiny_bytes" = 24,
    /// The inliner across units: the most code bytes of a callee taken at a call inside a loop, or at few calls.
    InlineLoopBytes => "inline_loop_bytes" = 320,
    /// The inliner across units: the most code bytes of a callee with one call that is taken into its caller.
    InlineSingleCallBytes => "inline_single_call_bytes" = 480,
    /// The inliner across units: the most code bytes one caller takes in, over all its calls.
    InlineCallerAddedBytes => "inline_caller_added_bytes" = 1_600,
    /// The inliner across units: the most locals one caller takes in, over all its calls.
    InlineCallerAddedLocals => "inline_caller_added_locals" = 256,
    /// The inliner across units: a callee of at most this many code bytes is taken at a call inside a loop however
    /// many calls it has; a larger one (up to `inline_loop_bytes`) only if it has at most `inline_loop_few_sites`.
    InlineLoopAnySitesBytes => "inline_loop_any_sites_bytes" = 120,
    /// The inliner across units: the most call sites a callee larger than `inline_loop_any_sites_bytes` may have
    /// and still be taken inside a loop.
    InlineLoopFewSites => "inline_loop_few_sites" = 24,
    /// How many times the inliner across units runs, the fold after each. A round splices each callee's body as it
    /// was before that round, so the calls inside it arrive unlooked-at; the next round takes them. 1 is one round;
    /// a third round bought 0.4 to 0.8% of instructions for 4% more code. Two by default,
    /// the second within `inline_later_round_caller_added_bytes`.
    InlineRounds => "inline_rounds" = 2,
    /// The inliner across units, in every round after the first: the most code bytes of a callee taken at more than
    /// one call (it caps the tiny and loop sizes in those rounds; a callee with one call is taken as in the first).
    InlineLaterRoundBytes => "inline_later_round_bytes" = 320,
    /// The inliner across units, in every round after the first: the most code bytes one caller takes in, over all
    /// its calls in that round. 800 has the whole gain of the first round's bound (1,600) for less code; 200 is
    /// 0.1 to 0.3% of the workloads' instructions slower and 1.6 to 2% smaller.
    InlineLaterRoundCallerAddedBytes => "inline_later_round_caller_added_bytes" = 800,
    /// The inliner across units: a callee with one call, not pinned, larger than `inline_single_call_bytes` and of at
    /// most this many code bytes, is moved into its caller and removed. It adds no code, so it does not count against
    /// the caller's budget. 0 moves none. On by default only because a second round follows: a move in the only
    /// round carries the callee without that round's calls taken in it.
    InlineMovedBytes => "inline_moved_bytes" = 65_536,
    /// The inliner across units: the most code bytes a caller may reach by taking moved callees, so the engine still
    /// compiles each function in reasonable time.
    InlineMovedCallerBytes => "inline_moved_caller_bytes" = 8_192,
    /// The inliner across units: the first round (counted from 0) that moves one-call callees. A round before it
    /// leaves them, so the round that moves one carries its body with the calls the earlier rounds took in it.
    InlineMovedFromRound => "inline_moved_from_round" = 0,
    /// The inliner across units, in a link with a profile (`profile.rs`): a function is hot that was entered within
    /// this many bits of the function entered most (6: at least a 64th as often, to the bit). On `rp_tree_large`,
    /// measured over 200 rounds with a profile of 5: 4 is 1.5% of processor time slower, 8 as fast and 1.4% larger.
    InlineHotSpanBits => "inline_hot_span_bits" = 6,
    /// The inliner across units, in a link with a profile: the most code bytes of a hot callee taken at a hot call
    /// (in a loop of a caller that ran, or anywhere in a hot caller), however many calls it has. 640 is as fast
    /// and 1.4% larger; 1,280 is slower.
    InlineHotBytes => "inline_hot_bytes" = 480,
    /// The inliner across units, in a link with a profile: the most code bytes one caller takes in over all its
    /// calls in a round, at a hot call. The other calls keep `inline_caller_added_bytes`, which this is never below.
    InlineHotCallerAddedBytes => "inline_hot_caller_added_bytes" = 3_200,
    /// The inliner across units, in a link with a profile: the most code bytes of a callee with more than one call
    /// that is still taken at a cold call (the caller or the callee never ran). A larger one stays a call there: a
    /// copy of it in code that does not run buys nothing. 0 takes 4.7% off `rp_tree_large`; 24 takes 4.2%.
    InlineColdBytes => "inline_cold_bytes" = 0,
}

/// The set holds one bit for each switch.
const _: () = assert!(Switch::ALL.len() <= u64::BITS as usize);

/// The settings of one link: each switch on or off, each limit's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Switches {
    /// One bit for each switch that is off, at the switch's place in the list.
    off: u64,
    /// Each limit's value, at the limit's place in the list.
    limits: [usize; Limit::ALL.len()],
}

impl Default for Switches {
    /// The settings of a link that names none.
    fn default() -> Self {
        let mut settings = Self { off: 0, limits: [0; Limit::ALL.len()] };
        for &switch in Switch::ALL {
            settings.set(switch, switch.on_unless_named());
        }
        for &limit in Limit::ALL {
            settings.limits[limit as usize] = limit.unless_named();
        }
        settings
    }
}

impl Switches {
    /// Reads the link program's settings, each as the name after `link.` and its value. The error is the text
    /// of a diagnostic: a setting this program does not have, a switch given a value other than `on` or `off`,
    /// or a limit given a value that is not a whole number.
    pub fn read<'a>(settings: impl IntoIterator<Item = (&'a str, &'a str)>) -> Result<Self, String> {
        let mut read = Self::default();
        for (name, value) in settings {
            let switch = Switch::ALL.iter().copied().find(|switch| switch.name() == name);
            let limit = Limit::ALL.iter().copied().find(|limit| limit.name() == name);
            match (switch, limit) {
                (Some(switch), _) => {
                    let on = match value {
                        ON => true,
                        OFF => false,
                        _ => return Err(format!("`link.{name}={value}`: a switch takes `{ON}` or `{OFF}`")),
                    };
                    read.set(switch, on);
                }
                (None, Some(limit)) => {
                    let Ok(number) = value.parse::<usize>() else {
                        return Err(format!(
                            "`link.{name}={value}`: a limit takes a whole number, written in decimal digits"
                        ));
                    };
                    read.limits[limit as usize] = number;
                }
                (None, None) => {
                    return Err(format!(
                        "`link.{name}={value}`: the link program has no setting of that name; its switches are {} \
                         and its limits are {}",
                        names(Switch::ALL.iter().map(|switch| switch.name())),
                        names(Limit::ALL.iter().map(|limit| limit.name()))
                    ));
                }
            }
        }
        Ok(read)
    }

    /// Whether the switch is on in the link.
    #[must_use]
    pub const fn on(self, switch: Switch) -> bool {
        self.off & (1 << switch as u32) == 0
    }

    /// The limit's value in the link.
    #[must_use]
    pub const fn limit(self, limit: Limit) -> usize {
        self.limits[limit as usize]
    }

    fn set(&mut self, switch: Switch, on: bool) {
        let bit = 1 << switch as u32;
        match on {
            true => self.off &= !bit,
            false => self.off |= bit,
        }
    }
}

/// Settings' names, for a diagnostic.
fn names(names: impl Iterator<Item = &'static str>) -> String {
    let quoted: Vec<String> = names.map(|name| format!("`{name}`")).collect();
    quoted.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Catches a switch that sets another pass than the one it names, or more than one: the leave-one-out table
    /// and a bisection would then blame the wrong pass. Both values, so a switch that is off unless named is
    /// reached by `on` as the others are by `off`.
    #[test]
    fn a_switch_sets_the_pass_it_names_and_no_other() {
        let unnamed = Switches::default();
        for &named in Switch::ALL {
            for (value, on) in [(OFF, false), (ON, true)] {
                let switches = Switches::read([(named.name(), value)]).unwrap();

                for &switch in Switch::ALL {
                    let expected = if switch == named {
                        on
                    } else {
                        unnamed.on(switch)
                    };
                    assert_eq!(switches.on(switch), expected, "{} with {}={value}", switch.name(), named.name());
                }
            }
        }
    }

    /// Catches a limit that sets another number than the one it names, or leaves its own as it was: a frontier
    /// measured over the limits would then credit the wrong one.
    #[test]
    fn a_limit_sets_the_number_it_names_and_no_other() {
        let unnamed = Switches::default();
        for &named in Limit::ALL {
            let switches = Switches::read([(named.name(), "7")]).unwrap();

            for &limit in Limit::ALL {
                let expected = if limit == named {
                    7
                } else {
                    unnamed.limit(limit)
                };
                assert_eq!(switches.limit(limit), expected, "{} with {}=7", limit.name(), named.name());
            }
            assert_eq!(switches.off, unnamed.off);
        }
    }

    /// Catches a setting that is quietly dropped: a misspelt name, a switch given a number or a limit given a
    /// word would leave the pass as it was in a link that asked for something else.
    #[test]
    fn a_setting_the_program_does_not_have_is_refused() {
        assert!(Switches::read([("fol", "off")]).is_err());
        assert!(Switches::read([("fold", "1")]).is_err());
        assert!(Switches::read([("inline_tiny_bytes", "off")]).is_err());
        assert!(Switches::read([("inline_tiny_bytes", "-1")]).is_err());
    }
}
