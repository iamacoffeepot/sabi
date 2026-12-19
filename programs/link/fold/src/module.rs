//! The linked module carried through the fold and step 11's rounds as its read templates, so its bodies are read once
//! and it is written once.
//!
//! Each pass decides a numbering of the functions it was given; the module applies it to its templates (each cut
//! renumbered, the functions not kept dropped) and composes it with the numbering since the module was read, through
//! which the sections that name functions (exports, start, elements, `name`) are written at the end. That gives the
//! bytes the passes gave when each wrote its module and the next read it again: a template is its body at its
//! shortest, which reading again gives back, and what a reading finds besides the bodies (which functions something
//! other than a call reaches) is found here again from the same sections and templates.

use crate::Numbering;
use crate::Parts;
use crate::Read;
use crate::Refusal;
use crate::Roots;
use crate::Switches;
use crate::Through;
use crate::Written;
use crate::inline::Round;
use crate::leb;
use crate::profile::Heat;
use crate::profile::Profile;
use crate::sections;
use crate::switches::Limit;

/// Where a function is after a pass, in the numbering the pass gave.
#[derive(Clone, Copy)]
pub(crate) enum Now {
    /// A function of its own, at this number.
    Itself(u32),
    /// Folded into the function at this number, which took its calls and its table slots.
    Folded(u32),
    /// Removed: nothing reached it.
    Removed,
}

impl Now {
    /// The number the function's references are written with: its own, or its survivor's. Nothing refers to a removed
    /// function, so its number is never written.
    fn number(self) -> u32 {
        match self {
            Now::Itself(number) | Now::Folded(number) => number,
            Now::Removed => 0,
        }
    }

    /// Where the function is once the next pass put each function of its numbering where `next` says.
    fn then(self, next: &[Now]) -> Now {
        match self {
            Now::Itself(at) => next[at as usize],
            Now::Folded(at) => match next[at as usize] {
                Now::Itself(number) | Now::Folded(number) => Now::Folded(number),
                Now::Removed => Now::Removed,
            },
            Now::Removed => Now::Removed,
        }
    }
}

impl Numbering {
    /// The numbering a pass wrote with when it put each function where `map` says.
    pub(crate) fn of(map: &[Now]) -> Self {
        let kept = map.iter().map(|now| matches!(now, Now::Itself(_))).collect();
        let renumbered = map.iter().map(|now| now.number()).collect();
        Numbering { kept, renumbered }
    }

    /// Every one of `total` functions kept at its number.
    fn unchanged(total: usize) -> Self {
        Numbering { kept: vec![true; total], renumbered: (0..total as u32).collect() }
    }
}

/// A linked module carried between the passes.
pub(crate) struct Module<'a> {
    /// The module in its numbering now: the sections are the input's, the types and templates those of the functions
    /// defined now, and which functions are pinned is found again after each pass.
    pub(crate) read: Read<'a>,
    /// What names a function outside the code, in the input's numbering.
    roots: Roots,
    /// For each function of the input, imports first: where it is now.
    since_read: Vec<Now>,
    /// For each function of the input, imports first: what the link's profile says of it. Empty in a link with no
    /// profile, where no function is listed.
    heats: Vec<Heat>,
}

impl<'a> Module<'a> {
    pub(crate) fn read(module: &'a [u8]) -> Result<Self, Refusal> {
        let (read, roots, _) = crate::read_measured(module)?;
        let since_read = (0..read.pinned.len() as u32).map(Now::Itself).collect();
        Ok(Module { read, roots, since_read, heats: Vec::new() })
    }

    /// Finds what `profile` says of each function, by the name the input's `name` section gives it. A function with
    /// no name there, or one the profile does not list, stays unlisted.
    pub(crate) fn heat_by(&mut self, profile: &Profile, switches: Switches) -> Result<(), Refusal> {
        if profile.is_none() {
            return Ok(());
        }
        let hot_span_bits = switches.limit(Limit::InlineHotSpanBits);
        let mut heats = vec![Heat::Unlisted; self.since_read.len()];
        for section in self.read.sections.iter().filter(|section| section.id == sections::CUSTOM) {
            let (name, contents) = sections::custom(section.payload)?;
            if name != b"name" {
                continue;
            }
            for subsection in sections::names(contents)? {
                let sections::Names::Functions(entries) = subsection else {
                    continue;
                };
                for (function, sized_name) in entries {
                    let mut at = 0;
                    leb::read_index(sized_name, &mut at)?;
                    heats[function as usize] = profile.heat(&sized_name[at..], hot_span_bits);
                }
            }
        }
        self.heats = heats;
        Ok(())
    }

    /// What the profile says of each function of the numbering now. A function that took others in a fold has the
    /// hottest of their heats: the measured module had one function for them all.
    pub(crate) fn heats(&self) -> Vec<Heat> {
        let mut now = vec![Heat::Unlisted; self.read.pinned.len()];
        for (heat, function) in self.heats.iter().zip(&self.since_read) {
            if let Now::Itself(number) | Now::Folded(number) = function {
                let held = &mut now[*number as usize];
                *held = (*held).max(*heat);
            }
        }
        now
    }

    /// Makes each call through a constant table slot a direct call (`direct.rs`). It renumbers nothing.
    pub(crate) fn direct_calls(&mut self) -> Result<(), Refusal> {
        for (index, template) in crate::direct::direct_calls(&self.read)? {
            self.read.templates[index] = template;
        }
        Ok(())
    }

    /// Folds the functions that are the same, as a fold of the module's bytes would.
    pub(crate) fn fold(&mut self, switches: Switches) {
        let (numbering, _) = crate::folding(&self.read, switches);
        // Imports are kept at their numbers.
        let folded = (0..numbering.kept.len()).map(|function| {
            let number = numbering.renumbered[function];
            match numbering.kept[function] {
                true => Now::Itself(number),
                false => Now::Folded(number),
            }
        });
        self.renumber(&folded.collect::<Vec<_>>());
    }

    /// Takes a round of step 11: its rewritten bodies, then its sweep.
    pub(crate) fn take(&mut self, round: Round) {
        for (index, template) in round.rewritten {
            self.read.templates[index] = template;
        }
        self.renumber(&round.swept);
    }

    /// How the sections that name functions are written once a pass put each function of the numbering now where
    /// `next` says.
    pub(crate) fn references_after(&self, next: &[Now]) -> Numbering {
        let since_read: Vec<Now> = self.since_read.iter().map(|now| now.then(next)).collect();
        Numbering::of(&since_read)
    }

    /// The module written, as far as `through` says.
    pub(crate) fn emitted_through(&self, through: Through) -> Result<Written, Refusal> {
        let bodies = Numbering::unchanged(self.read.pinned.len());
        let references = Numbering::of(&self.since_read);
        crate::emit(&self.read.parts(), &bodies, &references, through)
    }

    /// Puts each function where `next` says: the templates and types of those not kept go, every cut takes its new
    /// number, and which functions are pinned is found again.
    fn renumber(&mut self, next: &[Now]) {
        let imported = self.read.imported;
        let kept = |index: &usize| matches!(next[imported + index], Now::Itself(_));
        let templates = std::mem::take(&mut self.read.templates).into_iter().enumerate();
        self.read.templates = templates
            .filter(|(index, _)| kept(index))
            .map(|(_, mut template)| {
                for cut in &mut template.cuts {
                    cut.function = next[cut.function as usize].number();
                }
                template
            })
            .collect();
        let types = self.read.types.iter().enumerate();
        self.read.types = types.filter(|(index, _)| kept(index)).map(|(_, type_index)| *type_index).collect();

        for now in &mut self.since_read {
            *now = now.then(next);
        }

        let roots = self.roots.renumbered(|function| self.since_read[function as usize].number());
        let total = imported + self.read.types.len();
        (self.read.pinned, self.read.kept_as_itself) = crate::pins(total, &roots, &self.read.templates);
    }
}

impl Read<'_> {
    /// The module's parts to write, with every body as read.
    pub(crate) fn parts(&self) -> Parts<'_, '_> {
        Parts {
            sections: &self.sections,
            imported: self.imported,
            types: &self.types,
            templates: self.templates.iter().collect(),
        }
    }
}
