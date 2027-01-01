use std::ops::{Add, AddAssign, Neg, Sub};

/// Number of scaled points in one typographic point.
pub const SP_PER_POINT: i64 = 65_536;

/// A fixed-point dimension stored as an integer number of scaled points.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Scaled(i64);

impl Scaled {
    /// The zero dimension.
    pub const ZERO: Self = Self(0);

    /// Creates a dimension from a raw scaled-point count.
    pub const fn from_sp(value: i64) -> Self {
        Self(value)
    }

    /// Creates a dimension from a whole number of typographic points.
    pub const fn whole_points(points: i64) -> Self {
        Self(points * SP_PER_POINT)
    }

    /// Converts font design units (1/1000 em) to scaled points, rounding to nearest.
    pub fn from_font_units(units: u16, size: Self) -> Self {
        let numerator = i64::from(units) * size.0;
        Self((numerator + 500) / 1000)
    }

    /// Returns the underlying scaled-point count.
    pub const fn raw(self) -> i64 {
        self.0
    }

    /// Converts to TeX typographic points without changing units.
    pub fn to_points(self) -> f32 {
        self.0 as f32 / SP_PER_POINT as f32
    }
}

impl Add for Scaled {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self(self.0 + other.0)
    }
}

impl AddAssign for Scaled {
    fn add_assign(&mut self, other: Self) {
        self.0 += other.0;
    }
}

impl Sub for Scaled {
    type Output = Self;

    fn sub(self, other: Self) -> Self {
        Self(self.0 - other.0)
    }
}

impl Neg for Scaled {
    type Output = Self;

    fn neg(self) -> Self {
        Self(-self.0)
    }
}

impl std::iter::Sum for Scaled {
    fn sum<I: Iterator<Item = Self>>(iter: I) -> Self {
        iter.fold(Self::ZERO, Add::add)
    }
}

/// Adjustable horizontal or vertical spacing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum GlueOrder {
    /// Finite glue such as `pt`.
    Normal,
    /// First infinite order (`fil`).
    Fil,
    /// Second infinite order (`fill`).
    Fill,
    /// Third infinite order (`filll`).
    Filll,
}

impl GlueOrder {
    /// Returns the TeX order rank, with finite glue at zero.
    pub const fn rank(self) -> u8 {
        match self {
            Self::Normal => 0,
            Self::Fil => 1,
            Self::Fill => 2,
            Self::Filll => 3,
        }
    }

    /// Returns the TeX unit name for an infinite component.
    pub const fn unit(self) -> Option<&'static str> {
        match self {
            Self::Normal => None,
            Self::Fil => Some("fil"),
            Self::Fill => Some("fill"),
            Self::Filll => Some("filll"),
        }
    }

    /// Converts a stored order rank back to an order.
    pub const fn from_rank(rank: u8) -> Self {
        match rank {
            0 => Self::Normal,
            1 => Self::Fil,
            2 => Self::Fill,
            _ => Self::Filll,
        }
    }
}

/// Adjustable horizontal or vertical spacing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Glue {
    /// Natural width at zero adjustment.
    pub width: Scaled,
    /// Maximum additional width per unit of positive adjustment ratio.
    pub stretch: Scaled,
    /// Maximum removable width per unit of negative adjustment ratio.
    pub shrink: Scaled,
}

impl Glue {
    /// Creates glue from its natural, stretchable, and shrinkable components.
    pub const fn new(width: Scaled, stretch: Scaled, shrink: Scaled) -> Self {
        Self {
            width,
            stretch,
            shrink,
        }
    }

    /// Creates rigid glue that cannot stretch or shrink.
    pub const fn fixed(width: Scaled) -> Self {
        Self::new(width, Scaled::ZERO, Scaled::ZERO)
    }

    /// Returns glue whose natural width is adjusted by a ratio.
    pub fn adjusted(self, ratio: f64) -> Self {
        let source = if ratio >= 0.0 {
            self.stretch
        } else {
            self.shrink
        };
        let delta = (source.raw() as f64 * ratio).round() as i64;
        Self {
            width: self.width + Scaled::from_sp(delta),
            ..self
        }
    }

    /// Adds two finite glue values component by component.
    pub fn adding(self, other: Self) -> Self {
        Self {
            width: self.width + other.width,
            stretch: self.stretch + other.stretch,
            shrink: self.shrink + other.shrink,
        }
    }
}

/// Glue with explicit finite or infinite stretch and shrink orders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrderedGlue {
    /// Natural width at zero adjustment.
    pub width: Scaled,
    /// Maximum additional width per unit of positive adjustment ratio.
    pub stretch: Scaled,
    /// Order of the stretch component.
    pub stretch_order: GlueOrder,
    /// Maximum removable width per unit of negative adjustment ratio.
    pub shrink: Scaled,
    /// Order of the shrink component.
    pub shrink_order: GlueOrder,
}

impl OrderedGlue {
    /// Creates finite glue from its natural, stretchable, and shrinkable components.
    pub const fn new(width: Scaled, stretch: Scaled, shrink: Scaled) -> Self {
        Self::with_orders(width, stretch, GlueOrder::Normal, shrink, GlueOrder::Normal)
    }

    /// Creates glue with explicit stretch and shrink orders.
    pub const fn with_orders(
        width: Scaled,
        stretch: Scaled,
        stretch_order: GlueOrder,
        shrink: Scaled,
        shrink_order: GlueOrder,
    ) -> Self {
        Self {
            width,
            stretch,
            stretch_order,
            shrink,
            shrink_order,
        }
    }

    /// Creates rigid glue that cannot stretch or shrink.
    pub const fn fixed(width: Scaled) -> Self {
        Self::new(width, Scaled::ZERO, Scaled::ZERO)
    }

    /// Converts finite glue to ordered glue.
    pub const fn from_glue(glue: Glue) -> Self {
        Self::new(glue.width, glue.stretch, glue.shrink)
    }

    /// Drops the order information to produce legacy glue.
    pub const fn to_glue(self) -> Glue {
        Glue::new(self.width, self.stretch, self.shrink)
    }

    /// Adjusts only the component matching `order`, following TeX's glue setting.
    pub fn adjusted_at(self, ratio: f64, order: GlueOrder) -> Self {
        let (source, source_order) = if ratio >= 0.0 {
            (self.stretch, self.stretch_order)
        } else {
            (self.shrink, self.shrink_order)
        };
        if source_order != order {
            return self;
        }
        let delta = (source.raw() as f64 * ratio).round() as i64;
        Self {
            width: self.width + Scaled::from_sp(delta),
            ..self
        }
    }

    /// Adds two glue values using TeX's highest-order component rule.
    pub fn adding(self, other: Self) -> Self {
        let (stretch, stretch_order) = add_component(
            self.stretch,
            self.stretch_order,
            other.stretch,
            other.stretch_order,
        );
        let (shrink, shrink_order) = add_component(
            self.shrink,
            self.shrink_order,
            other.shrink,
            other.shrink_order,
        );
        Self {
            width: self.width + other.width,
            stretch,
            stretch_order,
            shrink,
            shrink_order,
        }
    }
}

fn add_component(
    left: Scaled,
    left_order: GlueOrder,
    right: Scaled,
    right_order: GlueOrder,
) -> (Scaled, GlueOrder) {
    match left_order.cmp(&right_order) {
        std::cmp::Ordering::Greater => (left, left_order),
        std::cmp::Ordering::Less => (right, right_order),
        std::cmp::Ordering::Equal => (left + right, left_order),
    }
}
