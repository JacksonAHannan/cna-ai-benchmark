//! The four supply commodities of §§49–54, each held as its own stock.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Resource {
    Ammo,
    Fuel,
    #[default]
    Stores,
    Water,
}

impl Resource {
    /// In the column order of the §54 dump maxima.
    pub const ALL: [Resource; 4] = [Self::Ammo, Self::Fuel, Self::Stores, Self::Water];

    /// Port capacity one point uses, in 24ths of a ton (§54.5, §55.16). Water
    /// comes out of the ground, not through the port.
    pub fn tonnage_24ths(self) -> u64 {
        match self {
            Self::Ammo => 96,
            Self::Fuel => 3,
            Self::Stores => 24,
            Self::Water => 0,
        }
    }

    /// §54.5 weights: the supply points that `tons` of this cargo make. A point
    /// weighs 4 tons of ammo, 1/8 ton of fuel, 1 ton of stores, 1/6 ton of water.
    pub fn points_in(self, tons: u32) -> u32 {
        match self {
            Self::Ammo => tons / 4,
            Self::Fuel => tons.saturating_mul(8),
            Self::Stores => tons,
            Self::Water => tons.saturating_mul(6),
        }
    }
}

impl std::fmt::Display for Resource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Ammo => "ammo",
            Self::Fuel => "fuel",
            Self::Stores => "stores",
            Self::Water => "water",
        })
    }
}

/// Supply points of each commodity: what a depot holds, may hold, or ships.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stock {
    pub ammo: u32,
    pub fuel: u32,
    pub stores: u32,
    pub water: u32,
}

impl Stock {
    pub fn from_fn(mut points: impl FnMut(Resource) -> u32) -> Self {
        let mut stock = Self::default();
        for resource in Resource::ALL {
            stock[resource] = points(resource);
        }
        stock
    }

    pub fn total(&self) -> u32 {
        Resource::ALL
            .iter()
            .fold(0, |sum, &r| sum.saturating_add(self[r]))
    }
}

impl std::ops::Index<Resource> for Stock {
    type Output = u32;
    fn index(&self, resource: Resource) -> &u32 {
        match resource {
            Resource::Ammo => &self.ammo,
            Resource::Fuel => &self.fuel,
            Resource::Stores => &self.stores,
            Resource::Water => &self.water,
        }
    }
}

impl std::ops::IndexMut<Resource> for Stock {
    fn index_mut(&mut self, resource: Resource) -> &mut u32 {
        match resource {
            Resource::Ammo => &mut self.ammo,
            Resource::Fuel => &mut self.fuel,
            Resource::Stores => &mut self.stores,
            Resource::Water => &mut self.water,
        }
    }
}

impl std::fmt::Display for Stock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} ammo, {} fuel, {} stores, {} water",
            self.ammo, self.fuel, self.stores, self.water
        )
    }
}

/// The Axis standing order: the share of convoy tonnage loaded with each cargo.
/// Convoys carry fuel, ammunition and stores; water comes from wells (§56.22).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConvoyMix {
    #[serde(default)]
    pub ammo_percent: u8,
    #[serde(default)]
    pub fuel_percent: u8,
    #[serde(default)]
    pub stores_percent: u8,
}

impl ConvoyMix {
    pub fn percent(&self, resource: Resource) -> u8 {
        match resource {
            Resource::Ammo => self.ammo_percent,
            Resource::Fuel => self.fuel_percent,
            Resource::Stores => self.stores_percent,
            Resource::Water => 0,
        }
    }

    pub fn is_valid(&self) -> bool {
        Resource::ALL
            .iter()
            .map(|&r| u32::from(self.percent(r)))
            .sum::<u32>()
            == 100
    }

    /// The points a convoy of `tons` delivers when loaded to this order.
    pub fn load(&self, tons: u32) -> Stock {
        Stock::from_fn(|resource| {
            let share = u64::from(tons) * u64::from(self.percent(resource)) / 100;
            resource.points_in(share as u32)
        })
    }
}
