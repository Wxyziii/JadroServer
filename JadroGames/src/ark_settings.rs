//! The settings Jadro offers in a form, by file and by mod. Everything else is reachable in the
//! text editor. An empty default means Jadro doesn't know it, so it isn't shown as one.

use crate::ark_ini::{Kind, Setting};

const RATE: Kind = Kind::Number(0.0, 100_000.0);
const ANY: Kind = Kind::Number(-1_000_000_000.0, 1_000_000_000.0);

macro_rules! settings {
    ($($group:literal { $($key:literal, $title:literal, $kind:expr, $default:literal, $hint:literal;)* })*) => {
        &[$($(Setting { key: $key, title: $title, group: $group, kind: $kind, default: $default, hint: $hint },)*)*]
    };
}

/// In `GameUserSettings.ini`, section `[ServerSettings]`.
pub const IN_SERVER: &[Setting] = settings! {
    "Rules" {
        "ServerPVE", "PvE", Kind::Bool, "False", "Players can't hurt each other.";
        "ServerHardcore", "Hardcore", Kind::Bool, "False", "A dead character starts again at level 1.";
        "ServerCrosshair", "Crosshair", Kind::Bool, "True", "";
        "AllowThirdPersonPlayer", "Third-Person View", Kind::Bool, "True", "";
        "ShowMapPlayerLocation", "Show Position on Map", Kind::Bool, "True", "";
        "AllowFlyerCarryPvE", "Flyers Carry Wild Creatures in PvE", Kind::Bool, "False", "";
        "DisableStructureDecayPvE", "No Structure Decay in PvE", Kind::Bool, "False", "";
        "DifficultyOffset", "Difficulty", Kind::Number(0.0, 1.0), "1.0", "From 0 to 1.";
        "OverrideOfficialDifficulty", "Highest Difficulty", Kind::Number(0.0, 100.0), "0.0", "5 gives wild creatures up to level 150. 0 leaves it to the map.";
        "EnablePvPGamma", "Gamma Command in PvP", Kind::Bool, "False", "Players may brighten the picture.";
        "DisablePvEGamma", "No Gamma Command in PvE", Kind::Bool, "False", "";
        "PreventOfflinePvP", "Offline Raid Protection", Kind::Bool, "False", "Structures and creatures can't be hurt while their whole tribe is offline.";
        "ServerForceNoHUD", "No On-Screen Display", Kind::Bool, "False", "";
        "ShowFloatingDamageText", "Show Damage Numbers", Kind::Bool, "False", "";
        "AllowHitMarkers", "Hit Markers", Kind::Bool, "True", "";
        "AllowTekSuitPowersInGenesis", "Tek Suit Powers in Genesis", Kind::Bool, "False", "";
        "DisableWeatherFog", "No Fog", Kind::Bool, "False", "";
        "RandomSupplyCratePoints", "Random Supply Crate Places", Kind::Bool, "False", "";
    }
    "Rates" {
        "XPMultiplier", "Experience", RATE, "1.0", "";
        "HarvestAmountMultiplier", "Harvest Amount", RATE, "1.0", "";
        "HarvestHealthMultiplier", "Harvest Health", RATE, "1.0", "How long a resource lasts.";
        "TamingSpeedMultiplier", "Taming Speed", RATE, "1.0", "";
        "ResourcesRespawnPeriodMultiplier", "Resource Respawn Time", RATE, "1.0", "Lower is faster.";
        "ItemStackSizeMultiplier", "Stack Size", RATE, "1.0", "";
        "ClampResourceHarvestDamage", "Limit Harvest by Resource Health", Kind::Bool, "False", "";
        "UseOptimizedHarvestingHealth", "Simplified Harvesting", Kind::Bool, "False", "Easier on the server with high harvest rates, but gives fewer rare resources.";
    }
    "Day and Night" {
        "DayCycleSpeedScale", "Day Cycle Speed", RATE, "1.0", "";
        "DayTimeSpeedScale", "Daytime Speed", RATE, "1.0", "Lower makes days longer.";
        "NightTimeSpeedScale", "Night Speed", RATE, "1.0", "Higher makes nights shorter.";
    }
    "Players" {
        "PlayerDamageMultiplier", "Damage", RATE, "1.0", "";
        "PlayerResistanceMultiplier", "Damage Taken", RATE, "1.0", "Lower is tougher.";
        "PlayerCharacterFoodDrainMultiplier", "Food Drain", RATE, "1.0", "";
        "PlayerCharacterWaterDrainMultiplier", "Water Drain", RATE, "1.0", "";
        "PlayerCharacterStaminaDrainMultiplier", "Stamina Drain", RATE, "1.0", "";
        "PlayerCharacterHealthRecoveryMultiplier", "Health Recovery", RATE, "1.0", "";
        "KickIdlePlayersPeriod", "Kick Idle Players After", Kind::Whole(0.0, 1_000_000.0), "3600", "Seconds.";
        "PreventDiseases", "No Diseases", Kind::Bool, "False", "";
        "NonPermanentDiseases", "Diseases End on Respawn", Kind::Bool, "False", "";
        "PreventSpawnAnimations", "Skip Wake-Up Animation", Kind::Bool, "False", "";
    }
    "Creatures" {
        "DinoCountMultiplier", "Number of Wild Creatures", RATE, "1.0", "More use more memory.";
        "DinoDamageMultiplier", "Damage", RATE, "1.0", "";
        "DinoResistanceMultiplier", "Damage Taken", RATE, "1.0", "Lower is tougher.";
        "DinoCharacterFoodDrainMultiplier", "Food Drain", RATE, "1.0", "";
        "MaxTamedDinos", "Most Tamed Creatures", Kind::Whole(0.0, 100_000.0), "5000", "";
        "DinoCharacterStaminaDrainMultiplier", "Stamina Drain", RATE, "1.0", "";
        "DinoCharacterHealthRecoveryMultiplier", "Health Recovery", RATE, "1.0", "";
        "ServerAutoForceRespawnWildDinosInterval", "Respawn All Wild Creatures After", Kind::Whole(0.0, 1_000_000_000.0), "0", "Seconds, at a restart. 604800 is a week, 0 is never.";
        "AllowRaidDinoFeeding", "Titanosaurs Can Be Fed", Kind::Bool, "False", "Tames that would starve can be kept.";
        "RaidDinoCharacterFoodDrainMultiplier", "Titanosaur Food Drain", RATE, "1.0", "";
        "bForceCanRideFliers", "Flyers Can Be Ridden on Every Map", Kind::Bool, "", "";
    }
    "Structures" {
        "StructureDamageMultiplier", "Damage", RATE, "1.0", "";
        "StructureResistanceMultiplier", "Damage Taken", RATE, "1.0", "Lower is tougher.";
        "TheMaxStructuresInRange", "Most Structures in Range", Kind::Whole(1.0, 1_000_000.0), "10500", "";
        "ForceAllStructureLocking", "New Structures Start Locked", Kind::Bool, "False", "";
        "AllowIntegratedSPlusStructures", "Built-In S+ Structures", Kind::Bool, "True", "";
        "AllowCaveBuildingPvE", "Build in Caves in PvE", Kind::Bool, "False", "";
        "EnableExtraStructurePreventionVolumes", "No Building in Resource-Rich Areas", Kind::Bool, "False", "";
        "PvEAllowStructuresAtSupplyDrops", "Build at Supply Drops in PvE", Kind::Bool, "False", "";
        "AlwaysAllowStructurePickup", "Always Allow Pickup", Kind::Bool, "False", "Not only shortly after placing.";
        "StructurePickupTimeAfterPlacement", "Pickup Time After Placing", RATE, "30", "Seconds.";
        "StructurePickupHoldDuration", "Hold to Pick Up", RATE, "0.5", "Seconds. 0 picks up at once.";
        "PerPlatformMaxStructuresMultiplier", "Structures on Platform Saddles", RATE, "1.0", "Higher allows more.";
        "MaxPlatformSaddleStructureLimit", "Most Platform Saddles With Structures", Kind::Whole(0.0, 1_000_000.0), "", "On the whole map.";
        "MaxGateFrameOnSaddles", "Gateways on Platform Saddles", Kind::Whole(0.0, 1_000_000.0), "", "";
        "OverrideStructurePlatformPrevention", "Turrets on Platform Saddles", Kind::Bool, "False", "Also other structures that aren't allowed there.";
        "DestroyUnconnectedWaterPipes", "Remove Loose Water Pipes", Kind::Bool, "False", "";
    }
    "Server" {
        "AutoSavePeriodMinutes", "Save Every", Kind::Number(1.0, 1440.0), "15", "Minutes.";
        "AdminLogging", "Show Admin Commands in Chat", Kind::Bool, "False", "";
        "NPCNetworkStasisRangeScalePlayerCountStart", "Save Work From This Many Players", Kind::Whole(0.0, 1_000_000.0), "", "Wild creatures far away rest earlier when the map is full.";
        "NPCNetworkStasisRangeScalePlayerCountEnd", "Save Most Work From This Many Players", Kind::Whole(0.0, 1_000_000.0), "", "";
        "NPCNetworkStasisRangeScalePercentEnd", "Smallest Range for Wild Creatures", Kind::Number(0.0, 1.0), "", "From 0 to 1, once the map is that full.";
    }
    "Tribes" {
        "TribeNameChangeCooldown", "Time Between Name Changes", Kind::Whole(0.0, 1_000_000.0), "15", "Minutes.";
        "PreventTribeAlliances", "No Alliances", Kind::Bool, "False", "";
        "AllowHideDamageSourceFromLogs", "Hide Damage Source in Tribe Log", Kind::Bool, "True", "";
        "TribeLogDestroyedEnemyStructures", "Log Destroyed Enemy Structures", Kind::Bool, "False", "";
    }
    "Tamed Creatures" {
        "TamedDinoDamageMultiplier", "Damage", RATE, "1.0", "";
        "TamedDinoResistanceMultiplier", "Damage Taken", RATE, "1.0", "Lower is tougher.";
        "MaxPersonalTamedDinos", "Most Tamed per Tribe", Kind::Whole(0.0, 1_000_000.0), "0", "0 is no limit.";
        "PersonalTamedDinosSaddleStructureCost", "Platform Saddle Counts As", Kind::Whole(0.0, 1_000_000.0), "", "Creatures toward the tribe's limit.";
        "PreventMateBoost", "No Mate Boost", Kind::Bool, "False", "";
        "AllowAnyoneBabyImprintCuddle", "Anyone in the Tribe Can Cuddle", Kind::Bool, "False", "";
        "DisableImprintDinoBuff", "No Bonus for the Imprinter", Kind::Bool, "False", "";
        "DisableDinoDecayPvE", "No Creature Decay in PvE", Kind::Bool, "False", "Otherwise others can claim creatures of tribes that stay away.";
        "PvPDinoDecay", "Creature Decay in PvP", Kind::Bool, "False", "";
        "PvEDinoDecayPeriodMultiplier", "Creature Decay Time", RATE, "1.0", "Higher is longer.";
        "AutoDestroyDecayedDinos", "Remove Decayed Creatures", Kind::Bool, "False", "Instead of leaving them to be claimed.";
        "EnableCryoSicknessPVE", "Cryo Sickness in PvE", Kind::Bool, "False", "";
    }
    "Structure Decay" {
        "PvPStructureDecay", "Decay in PvP", Kind::Bool, "False", "";
        "PvEStructureDecayPeriodMultiplier", "Decay Time in PvE", RATE, "1.0", "Higher is longer.";
        "PvPStructureDecayPeriodMultiplier", "Decay Time in PvP", RATE, "1.0", "Higher is longer.";
        "OnlyDecayUnsnappedCoreStructures", "Only Loose Core Structures Decay", Kind::Bool, "False", "";
        "FastDecayUnsnappedCoreStructures", "Loose Foundations Decay Fast", Kind::Bool, "False", "";
        "AutoDestroyOldStructuresMultiplier", "Remove Old Structures After", RATE, "0.0", "Times the decay time. 0 never removes them.";
    }
    "Transfers" {
        "PreventDownloadSurvivors", "No Character Downloads", Kind::Bool, "False", "Stops travel between maps.";
        "PreventDownloadItems", "No Item Downloads", Kind::Bool, "False", "";
        "PreventDownloadDinos", "No Creature Downloads", Kind::Bool, "False", "";
        "PreventUploadSurvivors", "No Character Uploads", Kind::Bool, "False", "Stops travel between maps.";
        "PreventUploadItems", "No Item Uploads", Kind::Bool, "False", "";
        "PreventUploadDinos", "No Creature Uploads", Kind::Bool, "False", "";
        "CrossARKAllowForeignDinoDownloads", "Creatures From Other Maps in Aberration", Kind::Bool, "False", "";
        "TributeCharacterExpirationSeconds", "Uploaded Characters Are Kept", Kind::Whole(0.0, 1_000_000_000.0), "", "Seconds. 86400 is a day.";
        "TributeItemExpirationSeconds", "Uploaded Items Are Kept", Kind::Whole(0.0, 1_000_000_000.0), "86400", "Seconds.";
        "TributeDinoExpirationSeconds", "Uploaded Creatures Are Kept", Kind::Whole(0.0, 1_000_000_000.0), "86400", "Seconds.";
        "MinimumDinoReuploadInterval", "Time Before Another Upload", Kind::Whole(0.0, 1_000_000_000.0), "0", "Seconds, for a creature that was just downloaded.";
    }
    "Chat and Notices" {
        "GlobalVoiceChat", "Voice Chat for the Whole Map", Kind::Bool, "False", "";
        "ProximityChat", "Text Chat Only Nearby", Kind::Bool, "False", "";
        "AlwaysNotifyPlayerJoined", "Tell Everyone Who Joins", Kind::Bool, "False", "";
        "AlwaysNotifyPlayerLeft", "Tell Everyone Who Leaves", Kind::Bool, "False", "";
    }
};

/// In `Game.ini`, section `[/script/shootergame.shootergamemode]`.
pub const IN_MODE: &[Setting] = settings! {
    "Breeding" {
        "MatingIntervalMultiplier", "Time Between Matings", RATE, "1.0", "Lower is faster.";
        "EggHatchSpeedMultiplier", "Egg Hatch Speed", RATE, "1.0", "";
        "BabyMatureSpeedMultiplier", "Baby Growth Speed", RATE, "1.0", "";
        "BabyFoodConsumptionSpeedMultiplier", "Baby Food Drain", RATE, "1.0", "";
        "BabyCuddleIntervalMultiplier", "Time Between Cuddles", RATE, "1.0", "Lower it when babies grow faster, or they can't be fully imprinted.";
        "BabyImprintAmountMultiplier", "Imprint per Cuddle", RATE, "1.0", "";
        "LayEggIntervalMultiplier", "Time Between Eggs", RATE, "1.0", "Lower is faster.";
        "BabyImprintingStatScaleMultiplier", "Imprint Bonus", RATE, "1.0", "";
        "BabyCuddleGracePeriodMultiplier", "Time to Answer a Cuddle", RATE, "1.0", "Higher gives you longer.";
        "BabyCuddleLoseImprintQualitySpeedMultiplier", "Imprint Loss Speed", RATE, "1.0", "After a missed cuddle. 0 loses nothing.";
    }
    "Items and Crops" {
        "GlobalSpoilingTimeMultiplier", "Spoiling Time", RATE, "1.0", "Higher keeps food longer.";
        "GlobalItemDecompositionTimeMultiplier", "Dropped Item Time", RATE, "1.0", "";
        "GlobalCorpseDecompositionTimeMultiplier", "Body Time", RATE, "1.0", "";
        "CropGrowthSpeedMultiplier", "Crop Growth Speed", RATE, "1.0", "";
        "FuelConsumptionIntervalMultiplier", "Fuel Time", RATE, "1.0", "Higher makes fuel last longer.";
        "SupplyCrateLootQualityMultiplier", "Supply Crate Quality", RATE, "1.0", "";
        "FishingLootQualityMultiplier", "Fishing Quality", RATE, "1.0", "";
        "CropDecaySpeedMultiplier", "Crop Decay Speed", RATE, "1.0", "Lower keeps crops longer.";
        "bAllowCustomRecipes", "Custom Recipes", Kind::Bool, "True", "";
        "CustomRecipeEffectivenessMultiplier", "Custom Recipe Effect", RATE, "1.0", "";
        "CustomRecipeSkillMultiplier", "Custom Recipe Skill Bonus", RATE, "1.0", "";
        "bDisableLootCrates", "No Supply Crates", Kind::Bool, "False", "";
        "GlobalPoweredBatteryDurabilityDecreasePerSecond", "Battery Use per Second", RATE, "", "";
    }
    "Experience" {
        "KillXPMultiplier", "Killing", RATE, "1.0", "";
        "HarvestXPMultiplier", "Harvesting", RATE, "1.0", "";
        "CraftXPMultiplier", "Crafting", RATE, "1.0", "";
        "GenericXPMultiplier", "Over Time", RATE, "1.0", "";
        "SpecialXPMultiplier", "Special Events", RATE, "1.0", "";
    }
    "Progress" {
        "bAutoUnlockAllEngrams", "Unlock All Engrams", Kind::Bool, "False", "";
        "bAllowUnlimitedRespecs", "Unlimited Mindwipes", Kind::Bool, "False", "";
        "bDisableStructurePlacementCollision", "Build Through Terrain", Kind::Bool, "False", "";
    }
    "Rules" {
        "bUseSingleplayerSettings", "Single-Player Settings", Kind::Bool, "False", "Changes many rates at once, on top of what is set here.";
        "bDisableGenesisMissions", "No Missions in Genesis", Kind::Bool, "False", "";
        "bShowCreativeMode", "Creative Mode", Kind::Bool, "False", "Adds a button for it to the pause menu.";
        "bDisableFriendlyFire", "No Friendly Fire in PvP", Kind::Bool, "False", "";
        "bPvEDisableFriendlyFire", "No Friendly Fire in PvE", Kind::Bool, "False", "";
        "bUseCorpseLocator", "Show Where Your Body Is", Kind::Bool, "", "A beam of light above it.";
        "UseCorpseLifeSpanMultiplier", "Time a Body Stays", RATE, "1.0", "";
    }
    "PvP and PvE Times" {
        "bAutoPvETimer", "Switch Between PvE and PvP", Kind::Bool, "False", "By the clock, with the two times below.";
        "bAutoPvEUseSystemTime", "Use the Server's Clock", Kind::Bool, "False", "Instead of the time in the game.";
        "AutoPvEStartTimeSeconds", "PvE Starts At", Kind::Whole(0.0, 86_400.0), "0", "Seconds after midnight. 64800 is 18:00.";
        "AutoPvEStopTimeSeconds", "PvE Ends At", Kind::Whole(0.0, 86_400.0), "0", "Seconds after midnight.";
        "PreventOfflinePvPConnectionInvincibleInterval", "Offline Protection Starts After", Kind::Whole(0.0, 1_000_000_000.0), "", "Seconds after the last tribe member leaves.";
        "bIncreasePvPRespawnInterval", "Longer Respawn When Killed Often", Kind::Bool, "", "";
        "IncreasePvPRespawnIntervalCheckPeriod", "Killed Again Within", Kind::Whole(0.0, 1_000_000_000.0), "", "Seconds.";
        "IncreasePvPRespawnIntervalMultiplier", "Respawn Time Grows By", RATE, "", "Times, for each further death.";
        "IncreasePvPRespawnIntervalBaseAmount", "First Extra Respawn Time", Kind::Whole(0.0, 1_000_000_000.0), "", "Seconds.";
        "PvPZoneStructureDamageMultiplier", "Structure Damage in Caves", RATE, "6.0", "Times.";
    }
    "Tribes" {
        "MaxNumberOfPlayersInTribe", "Players per Tribe", Kind::Whole(0.0, 1_000_000.0), "0", "0 is no limit.";
        "MaxAlliancesPerTribe", "Alliances per Tribe", Kind::Whole(0.0, 1_000_000.0), "", "";
        "MaxTribesPerAlliance", "Tribes per Alliance", Kind::Whole(0.0, 1_000_000.0), "", "";
        "bPvEAllowTribeWar", "Tribe Wars in PvE", Kind::Bool, "True", "When both tribes agree.";
        "bPvEAllowTribeWarCancel", "Agreed Wars Can Be Called Off", Kind::Bool, "False", "";
    }
    "Players" {
        "PlayerHarvestingDamageMultiplier", "Harvesting Damage", RATE, "1.0", "";
        "HairGrowthSpeedMultiplier", "Hair Growth Speed", RATE, "1.0", "";
    }
    "Creatures" {
        "WildDinoCharacterFoodDrainMultiplier", "Wild Food Drain", RATE, "1.0", "";
        "WildDinoTorporDrainMultiplier", "Wild Torpor Drain", RATE, "1.0", "Higher wakes them sooner.";
        "PassiveTameIntervalMultiplier", "Time Between Passive Feedings", RATE, "1.0", "Lower is faster.";
        "DinoTurretDamageMultiplier", "Damage Taken From Turrets", RATE, "1.0", "";
    }
    "Tamed Creatures" {
        "TamedDinoCharacterFoodDrainMultiplier", "Food Drain", RATE, "1.0", "";
        "TamedDinoTorporDrainMultiplier", "Torpor Drain", RATE, "1.0", "";
        "DinoHarvestingDamageMultiplier", "Harvesting Damage", RATE, "", "";
        "PoopIntervalMultiplier", "Time Between Droppings", RATE, "1.0", "Lower is more often.";
        "bPassiveDefensesDamageRiderlessDinos", "Spikes Hurt Riderless Creatures", Kind::Bool, "False", "";
        "bFlyerPlatformAllowUnalignedDinoBasing", "Strangers' Creatures on Flying Platforms", Kind::Bool, "False", "";
    }
    "Structures" {
        "bAllowPlatformSaddleMultiFloors", "Several Floors on Platform Saddles", Kind::Bool, "False", "";
        "bGenesisUseStructuresPreventionVolumes", "Keep Genesis Mission Areas Free", Kind::Bool, "False", "";
        "ResourceNoReplenishRadiusStructures", "Resources Stay Away From Structures", RATE, "1.0", "Lower lets them grow back closer.";
        "ResourceNoReplenishRadiusPlayers", "Resources Stay Away From Players", RATE, "1.0", "Lower lets them grow back closer.";
        "StructureDamageRepairCooldown", "Repair After Damage", Kind::Whole(0.0, 1_000_000_000.0), "180", "Seconds.";
    }
    "Structure Decay" {
        "FastDecayInterval", "Fast Decay Time", Kind::Whole(0.0, 1_000_000_000.0), "43200", "Seconds, for loose foundations and pillars.";
    }
    "Turrets" {
        "bLimitTurretsInRange", "Limit Turrets", Kind::Bool, "True", "";
        "LimitTurretsNum", "Most Turrets in Range", Kind::Whole(0.0, 1_000_000.0), "100", "";
        "LimitTurretsRange", "Range", RATE, "10000", "In the game's units.";
        "bHardLimitTurretsInRange", "Hard Limit", Kind::Bool, "False", "No more can be placed at all.";
    }
    "Points per Level: Players" {
        "PerLevelStatsMultiplier_Player[0]", "Health", RATE, "1.0", "";
        "PerLevelStatsMultiplier_Player[1]", "Stamina", RATE, "1.0", "";
        "PerLevelStatsMultiplier_Player[2]", "Torpidity", RATE, "1.0", "";
        "PerLevelStatsMultiplier_Player[3]", "Oxygen", RATE, "1.0", "";
        "PerLevelStatsMultiplier_Player[4]", "Food", RATE, "1.0", "";
        "PerLevelStatsMultiplier_Player[5]", "Water", RATE, "1.0", "";
        "PerLevelStatsMultiplier_Player[6]", "Temperature", RATE, "1.0", "";
        "PerLevelStatsMultiplier_Player[7]", "Weight", RATE, "1.0", "";
        "PerLevelStatsMultiplier_Player[8]", "Melee Damage", RATE, "1.0", "";
        "PerLevelStatsMultiplier_Player[9]", "Speed", RATE, "1.0", "";
        "PerLevelStatsMultiplier_Player[10]", "Fortitude", RATE, "1.0", "";
        "PerLevelStatsMultiplier_Player[11]", "Crafting Skill", RATE, "1.0", "";
    }
    "Points per Level: Tamed Creatures" {
        "PerLevelStatsMultiplier_DinoTamed[0]", "Health", RATE, "0.2", "";
        "PerLevelStatsMultiplier_DinoTamed[1]", "Stamina", RATE, "1.0", "";
        "PerLevelStatsMultiplier_DinoTamed[2]", "Torpidity", RATE, "1.0", "";
        "PerLevelStatsMultiplier_DinoTamed[3]", "Oxygen", RATE, "1.0", "";
        "PerLevelStatsMultiplier_DinoTamed[4]", "Food", RATE, "1.0", "";
        "PerLevelStatsMultiplier_DinoTamed[5]", "Water", RATE, "1.0", "";
        "PerLevelStatsMultiplier_DinoTamed[6]", "Temperature", RATE, "1.0", "";
        "PerLevelStatsMultiplier_DinoTamed[7]", "Weight", RATE, "1.0", "";
        "PerLevelStatsMultiplier_DinoTamed[8]", "Melee Damage", RATE, "0.17", "";
        "PerLevelStatsMultiplier_DinoTamed[9]", "Speed", RATE, "1.0", "";
        "PerLevelStatsMultiplier_DinoTamed[10]", "Fortitude", RATE, "1.0", "";
        "PerLevelStatsMultiplier_DinoTamed[11]", "Crafting Skill", RATE, "1.0", "";
    }
    "Points per Level: Wild Creatures" {
        "PerLevelStatsMultiplier_DinoWild[0]", "Health", RATE, "1.0", "";
        "PerLevelStatsMultiplier_DinoWild[1]", "Stamina", RATE, "1.0", "";
        "PerLevelStatsMultiplier_DinoWild[2]", "Torpidity", RATE, "1.0", "";
        "PerLevelStatsMultiplier_DinoWild[3]", "Oxygen", RATE, "1.0", "";
        "PerLevelStatsMultiplier_DinoWild[4]", "Food", RATE, "1.0", "";
        "PerLevelStatsMultiplier_DinoWild[5]", "Water", RATE, "1.0", "";
        "PerLevelStatsMultiplier_DinoWild[6]", "Temperature", RATE, "1.0", "";
        "PerLevelStatsMultiplier_DinoWild[7]", "Weight", RATE, "1.0", "";
        "PerLevelStatsMultiplier_DinoWild[8]", "Melee Damage", RATE, "1.0", "";
        "PerLevelStatsMultiplier_DinoWild[9]", "Speed", RATE, "1.0", "";
        "PerLevelStatsMultiplier_DinoWild[10]", "Fortitude", RATE, "1.0", "";
        "PerLevelStatsMultiplier_DinoWild[11]", "Crafting Skill", RATE, "1.0", "";
    }
};

/// In `GameUserSettings.ini`, section `[StructuresPlus]`. The names follow the keys.
pub const STRUCTURES_PLUS: &[Setting] = settings! {
    "Building" {
        "StructuresPlus::EnableQuickClimb", "Enable Quick Climb", Kind::Bool, "", "";
        "StructuresPlus::NoFoundationsRequired", "No Foundations Required", Kind::Bool, "", "";
        "StructuresPlus::ElevatorWeightMultiplier", "Elevator Weight Multiplier", ANY, "", "";
        "StructuresPlus::ElevatorSpeed", "Elevator Speed", ANY, "", "";
        "StructuresPlus::DisableSmoothBuild", "Disable Smooth Build", Kind::Bool, "", "";
        "StructuresPlus::EnableEngramOverride", "Enable Engram Override", Kind::Bool, "", "";
        "StructuresPlus::DisableUnlockingMapSpecificEngrams", "Disable Unlocking Map Specific Engrams", Kind::Bool, "", "";
        "StructuresPlus::OverrideTekEngrams", "Override Tek Engrams", Kind::Bool, "", "";
        "StructuresPlus::EnableStructureSound", "Enable Structure Sound", Kind::Bool, "", "";
        "StructuresPlus::ArePlatformsImmuneToDamage", "Are Platforms Immune to Damage", Kind::Bool, "", "";
        "StructuresPlus::DisableAbilityToHideStructures", "Disable Ability to Hide Structures", Kind::Bool, "", "";
        "StructuresPlus::RemoveScorchedEarthInsulationPenalty", "Remove Scorched Earth Insulation Penalty", Kind::Bool, "", "";
        "StructuresPlus::DefaultDoorConfig", "Default Door Config", ANY, "", "";
        "StructuresPlus::DisableAbilityToPlaceVacuumCompartmentsAboveWater", "Disable Ability to Place Vacuum Compartments Above Water", Kind::Bool, "", "";
        "StructuresPlus::DisableHitchingPostMatingBonus", "Disable Hitching Post Mating Bonus", Kind::Bool, "", "";
        "StructuresPlus::RemoveFloorRequirementFromStructurePlacement", "Remove Floor Requirement from Structure Placement", Kind::Bool, "", "";
        "StructuresPlus::AllowIntakeToPlaceWithoutWater", "Allow Intake to Place without Water", Kind::Bool, "", "";
        "StructuresPlus::AllowTekItemBlueprintCreation", "Allow Tek Item Blueprint Creation", Kind::Bool, "", "";
        "StructuresPlus::MinimumGlassTransparency", "Minimum Glass Transparency", ANY, "", "";
        "StructuresPlus::DisableFoundationStacking", "Disable Foundation Stacking", Kind::Bool, "", "";
        "StructuresPlus::AllowDynamicPillarNonFoundationSupport", "Allow Dynamic Pillar Non Foundation Support", Kind::Bool, "", "";
        "StructuresPlus::AllowInterDynamicPillarSupport", "Allow Inter Dynamic Pillar Support", Kind::Bool, "", "";
        "StructuresPlus::AllowMakingWeaponsAndArmorBPs", "Allow Making Weapons and Armor B Ps", Kind::Bool, "", "";
        "StructuresPlus::PreventFlameTurretDismount", "Prevent Flame Turret Dismount", Kind::Bool, "", "";
    }
    "Ranges" {
        "StructuresPlus::AdditionalSupportDistanceInFoundations", "Additional Support Distance", ANY, "", "In foundations.";
        "StructuresPlus::ResourcePullRangeInFoundations", "Resource Pull Range", ANY, "", "In foundations.";
        "StructuresPlus::TurbineMaxPowerDistanceInFoundations", "Turbine Max Power Distance", ANY, "", "In foundations.";
        "StructuresPlus::GardenerRangeInFoundations", "Gardener Range", ANY, "", "In foundations.";
        "StructuresPlus::SheepHerderRangeInFoundations", "Sheep Herder Range", ANY, "", "In foundations.";
        "StructuresPlus::ItemCollectorRangeInFoundations", "Item Collector Range", ANY, "", "In foundations.";
        "StructuresPlus::FarmerRangeInFoundations", "Farmer Range", ANY, "", "In foundations.";
        "StructuresPlus::MinShieldPlacementDistanceInFoundations", "Min Shield Placement Distance", ANY, "", "In foundations.";
        "StructuresPlus::MinTeleporterPlacementDistanceInFoundations", "Min Teleporter Placement Distance", ANY, "", "In foundations.";
        "StructuresPlus::BeeHiveWateringRangeInFoundations", "Bee Hive Watering Range", ANY, "", "In foundations.";
        "StructuresPlus::HatcheryRangeInFoundations", "Hatchery Range", ANY, "", "In foundations.";
        "StructuresPlus::NannyRangeInFoundations", "Nanny Range", ANY, "", "In foundations.";
        "StructuresPlus::AnimalTenderRangeInFoundations", "Animal Tender Range", ANY, "", "In foundations.";
        "StructuresPlus::FeedingTroughAdditionalRangeInFoundations", "Feeding Trough Extra Range", ANY, "", "In foundations.";
        "StructuresPlus::TekFeedingTroughAdditionalRangeInFoundations", "Tek Feeding Trough Extra Range", ANY, "", "In foundations.";
        "StructuresPlus::MutatorRangeInFoundations", "Mutator Range", ANY, "", "In foundations.";
    }
    "Grinder and Item Tools" {
        "StructuresPlus::DisableResourcePulling", "Disable Resource Pulling", Kind::Bool, "", "";
        "StructuresPlus::ResourceTransferCooldown", "Resource Transfer Cooldown", ANY, "", "";
        "StructuresPlus::GrinderResourceReturnPercent", "Grinder Resource Return Percent", ANY, "", "";
        "StructuresPlus::GrinderResourceReturnMax", "Grinder Resource Return Max", ANY, "", "";
        "StructuresPlus::DisableItemCollectorPoopDistribution", "Disable Item Collector Poop Distribution", Kind::Bool, "", "";
        "StructuresPlus::RaidTimerLimitMultiplier", "Raid Timer Limit Multiplier", ANY, "", "";
        "StructuresPlus::GrinderReturnBlockedResources", "Grinder Return Blocked Resources", Kind::Bool, "", "";
        "StructuresPlus::RemoveLearnedEngramRequirementFromConverter", "Remove Learned Engram Requirement from Converter", Kind::Bool, "", "";
        "StructuresPlus::RepulserMaxStrength", "Repulser Max Strength", ANY, "", "";
        "StructuresPlus::AllowGrindingMissionRewards", "Allow Grinding Mission Rewards", Kind::Bool, "", "";
        "StructuresPlus::DedicatedStorageAllowNonStackables", "Dedicated Storage Allow Non Stackables", Kind::Bool, "", "";
    }
    "Power" {
        "StructuresPlus::EnableGeneratorDecay", "Enable Generator Decay", Kind::Bool, "", "";
        "StructuresPlus::DisableGeneratorDuringStorm", "Disable Generator During Storm", Kind::Bool, "", "";
        "StructuresPlus::DisableElectronicsDuringStorm", "Disable Electronics During Storm", Kind::Bool, "", "";
        "StructuresPlus::MinWindForTurbine", "Min Wind for Turbine", ANY, "", "";
        "StructuresPlus::DisableAbilityToPlaceTekGeneratorOnSaddles", "Disable Ability to Place Tek Generator on Saddles", Kind::Bool, "", "";
        "StructuresPlus::AllowCatalyzerOutOfElement", "Allow Catalyzer Out of Element", Kind::Bool, "", "";
        "StructuresPlus::TekGeneratorFuelUseIntervalInSeconds", "Tek Generator Fuel Use Interval", ANY, "", "Seconds.";
        "StructuresPlus::ChargeInjectorAllowTekGen", "Charge Injector Allow Tek Gen", Kind::Bool, "", "";
    }
    "Strength" {
        "StructuresPlus::LargeWallHP", "Large Wall", ANY, "", "Health.";
        "StructuresPlus::XLWallHP", "XL Wall", ANY, "", "Health.";
        "StructuresPlus::FenceHP", "Fence", ANY, "", "Health.";
    }
    "Slots" {
        "StructuresPlus::AnimalTenderSlotCount", "Animal Tender", ANY, "", "";
        "StructuresPlus::AutoCrafterSlotCount", "Auto Crafter", ANY, "", "";
        "StructuresPlus::BeeHiveSlotCount", "Bee Hive", ANY, "", "";
        "StructuresPlus::BeerBarrelSlotCount", "Beer Barrel", ANY, "", "";
        "StructuresPlus::BookshelfSlotCount", "Bookshelf", ANY, "", "";
        "StructuresPlus::CampfireSlotCount", "Campfire", ANY, "", "";
        "StructuresPlus::ChargeStationSlotCount", "Charge Station", ANY, "", "";
        "StructuresPlus::ChemBenchSlotCount", "Chemistry Bench", ANY, "", "";
        "StructuresPlus::CloningChamberSlotCount", "Cloning Chamber", ANY, "", "";
        "StructuresPlus::CompostBinSlotCount", "Compost Bin", ANY, "", "";
        "StructuresPlus::CookingPotSlotCount", "Cooking Pot", ANY, "", "";
        "StructuresPlus::CrystalCrackerSlotCount", "Crystal Cracker", ANY, "", "";
        "StructuresPlus::CryoFridgeSlotCount", "Cryo Fridge", ANY, "", "";
        "StructuresPlus::DroneTerminalSlotCount", "Drone Terminal", ANY, "", "";
        "StructuresPlus::DyeriaSlotCount", "Dyeria", ANY, "", "";
        "StructuresPlus::FabricatorSlotCount", "Fabricator", ANY, "", "";
        "StructuresPlus::FarmerSlotCount", "Farmer", ANY, "", "";
        "StructuresPlus::FeedingTroughSlotCount", "Feeding Trough", ANY, "", "";
        "StructuresPlus::FireplaceSlotCount", "Fireplace", ANY, "", "";
        "StructuresPlus::ForgeSlotCount", "Forge", ANY, "", "";
        "StructuresPlus::FridgeSlotCount", "Fridge", ANY, "", "";
        "StructuresPlus::GardenerSlotCount", "Gardener", ANY, "", "";
        "StructuresPlus::GasCollectorSlotCount", "Gas Collector", ANY, "", "";
        "StructuresPlus::GeneratorSlotCount", "Generator", ANY, "", "";
        "StructuresPlus::GenomicsChamberSlotCount", "Genomics Chamber", ANY, "", "";
        "StructuresPlus::GrinderSlotCount", "Grinder", ANY, "", "";
        "StructuresPlus::HatcherySlotCount", "Hatchery", ANY, "", "";
        "StructuresPlus::IndustrialCookerSlotCount", "Industrial Cooker", ANY, "", "";
        "StructuresPlus::IndustrialForgeSlotCount", "Industrial Forge", ANY, "", "";
        "StructuresPlus::IndustrialGrillSlotCount", "Industrial Grill", ANY, "", "";
        "StructuresPlus::ItemCollectorSlotCount", "Item Collector", ANY, "", "";
        "StructuresPlus::ItemTranslocatorSlotCount", "Item Translocator", ANY, "", "";
        "StructuresPlus::LargeCropPlotSlotCount", "Large Crop Plot", ANY, "", "";
        "StructuresPlus::LargeStorageSlotCount", "Large Storage", ANY, "", "";
        "StructuresPlus::MediumCropPlotSlotCount", "Medium Crop Plot", ANY, "", "";
        "StructuresPlus::MetalStorageSlotCount", "Metal Storage", ANY, "", "";
        "StructuresPlus::MortarAndPestleSlotCount", "Mortar and Pestle", ANY, "", "";
        "StructuresPlus::NannySlotCount", "Nanny", ANY, "", "";
        "StructuresPlus::OilPumpSlotCount", "Oil Pump", ANY, "", "";
        "StructuresPlus::PreservingBinSlotCount", "Preserving Bin", ANY, "", "";
        "StructuresPlus::RepairStationSlotCount", "Repair Station", ANY, "", "";
        "StructuresPlus::ReplicatorSlotCount", "Replicator", ANY, "", "";
        "StructuresPlus::SeamlessSquarePlotSlotCount", "Seamless Square Plot", ANY, "", "";
        "StructuresPlus::SeamlessTrianglePlotSlotCount", "Seamless Triangle Plot", ANY, "", "";
        "StructuresPlus::SheepHerderSlotCount", "Sheep Herder", ANY, "", "";
        "StructuresPlus::SmallCropPlotSlotCount", "Small Crop Plot", ANY, "", "";
        "StructuresPlus::SmallStorageSlotCount", "Small Storage", ANY, "", "";
        "StructuresPlus::SmithySlotCount", "Smithy", ANY, "", "";
        "StructuresPlus::SPlusAutoTurretSlotCount", "S+ Auto Turret", ANY, "", "";
        "StructuresPlus::SPlusBallistaTurretSlotCount", "S+ Ballista Turret", ANY, "", "";
        "StructuresPlus::SPlusCraftingStationSlotCount", "S+ Crafting Station", ANY, "", "";
        "StructuresPlus::SPlusCannonTurretSlotCount", "S+ Cannon Turret", ANY, "", "";
        "StructuresPlus::SPlusFlameTurretSlotCount", "S+ Flame Turret", ANY, "", "";
        "StructuresPlus::SPlusHeavyTurretSlotCount", "S+ Heavy Turret", ANY, "", "";
        "StructuresPlus::SPlusMinigunTurretSlotCount", "S+ Minigun Turret", ANY, "", "";
        "StructuresPlus::SPlusRocketTurretSlotCount", "S+ Rocket Turret", ANY, "", "";
        "StructuresPlus::SPlusTranqTurretSlotCount", "S+ Tranq Turret", ANY, "", "";
        "StructuresPlus::TekChemBenchSlotCount", "Tek Chemistry Bench", ANY, "", "";
        "StructuresPlus::TekCookingPotSlotCount", "Tek Cooking Pot", ANY, "", "";
        "StructuresPlus::TekForgeSlotCount", "Tek Forge", ANY, "", "";
        "StructuresPlus::TekFridgeSlotCount", "Tek Fridge", ANY, "", "";
        "StructuresPlus::TekGeneratorSlotCount", "Tek Generator", ANY, "", "";
        "StructuresPlus::TekStorageSlotCount", "Tek Storage", ANY, "", "";
        "StructuresPlus::TekStoveSlotCount", "Tek Stove", ANY, "", "";
        "StructuresPlus::TekTreeSapSlotCount", "Tek Tree Sap", ANY, "", "";
        "StructuresPlus::TekTroughSlotCount", "Tek Trough", ANY, "", "";
        "StructuresPlus::TekTurretSlotCount", "Tek Turret", ANY, "", "";
        "StructuresPlus::TreeSapSlotCount", "Tree Sap", ANY, "", "";
        "StructuresPlus::VaultSlotCount", "Vault", ANY, "", "";
        "StructuresPlus::VesselSlotCount", "Vessel", ANY, "", "";
        "StructuresPlus::VivariumSlotCount", "Vivarium", ANY, "", "";
        "StructuresPlus::WaterTapSlotCount", "Water Tap", ANY, "", "";
    }
    "Crafting Speed" {
        "StructuresPlus::BeerBarrelCraftingSpeed", "Beer Barrel", ANY, "", "";
        "StructuresPlus::CampfireCraftingSpeed", "Campfire", ANY, "", "";
        "StructuresPlus::ChemistryBenchCraftingSpeed", "Chemistry Bench", ANY, "", "";
        "StructuresPlus::CompostBinCraftingSpeed", "Compost Bin", ANY, "", "";
        "StructuresPlus::CookingPotCraftingSpeed", "Cooking Pot", ANY, "", "";
        "StructuresPlus::DroneTerminalCraftingSpeed", "Drone Terminal", ANY, "", "";
        "StructuresPlus::DyeriaCraftingSpeed", "Dyeria", ANY, "", "";
        "StructuresPlus::ElementCatalyzerCraftingSpeed", "Element Catalyzer", ANY, "", "";
        "StructuresPlus::FabricatorCraftingSpeed", "Fabricator", ANY, "", "";
        "StructuresPlus::ForgeCraftingSpeed", "Forge", ANY, "", "";
        "StructuresPlus::FireplaceCraftingSpeed", "Fireplace", ANY, "", "";
        "StructuresPlus::FridgeCraftingSpeed", "Fridge", ANY, "", "";
        "StructuresPlus::GrinderCraftingSpeed", "Grinder", ANY, "", "";
        "StructuresPlus::IndustrialCookingPotCraftingSpeed", "Industrial Cooking Pot", ANY, "", "";
        "StructuresPlus::IndustrialForgeCraftingSpeed", "Industrial Forge", ANY, "", "";
        "StructuresPlus::IndustrialGrillCraftingSpeed", "Industrial Grill", ANY, "", "";
        "StructuresPlus::MortarAndPestleCraftingSpeed", "Mortar and Pestle", ANY, "", "";
        "StructuresPlus::PreservingBinCraftingSpeed", "Preserving Bin", ANY, "", "";
        "StructuresPlus::ReplicatorCraftingSpeed", "Replicator", ANY, "", "";
        "StructuresPlus::SmithyCraftingSpeed", "Smithy", ANY, "", "";
        "StructuresPlus::SPlusCraftingStationCraftingSpeed", "S+ Crafting Station", ANY, "", "";
        "StructuresPlus::TekChemBenchCraftingSpeed", "Tek Chemistry Bench", ANY, "", "";
        "StructuresPlus::TekCookingPotCraftingSpeed", "Tek Cooking Pot", ANY, "", "";
        "StructuresPlus::TekForgeCraftingSpeed", "Tek Forge", ANY, "", "";
        "StructuresPlus::TekStoveCraftingSpeed", "Tek Stove", ANY, "", "";
    }
    "Cloning and Mutator" {
        "StructuresPlus::CloningSpeedMultiplier", "Cloning Speed Multiplier", ANY, "", "";
        "StructuresPlus::CloningCostMultiplier", "Cloning Cost Multiplier", ANY, "", "";
        "StructuresPlus::DisableCloningCostMaximum", "Disable Cloning Cost Maximum", Kind::Bool, "", "";
        "StructuresPlus::MutatorPulseCost", "Mutator Pulse Cost", ANY, "", "";
        "StructuresPlus::MutatorBuffMaxStackCount", "Mutator Buff Max Stack Count", ANY, "", "";
        "StructuresPlus::MutatorPreventBreedingClonedOrNeutered", "Mutator Prevent Breeding Cloned Or Neutered", Kind::Bool, "", "";
    }
    "Shields" {
        "StructuresPlus::ShieldRespawnDelayInSeconds", "Shield Respawn Delay", ANY, "", "Seconds.";
        "StructuresPlus::ShieldRegenDelayInSeconds", "Shield Regen Delay", ANY, "", "Seconds.";
        "StructuresPlus::ShieldHealth", "Shield Health", ANY, "", "";
        "StructuresPlus::DisableShieldPlacementOnRaftsAndSaddles", "Disable Shield Placement on Rafts and Saddles", Kind::Bool, "", "";
        "StructuresPlus::DisableShieldRadiationProtection", "Disable Shield Radiation Protection", Kind::Bool, "", "";
        "StructuresPlus::ShieldRadiusMultiplier", "Shield Radius Multiplier", ANY, "", "";
    }
    "Teleporters and Transmitters" {
        "StructuresPlus::PersonalTeleporterBeaconLifespanInSeconds", "Personal Teleporter Beacon Lifespan", ANY, "", "Seconds.";
        "StructuresPlus::DisablePersonalTeleporterBeacon", "Disable Personal Teleporter Beacon", Kind::Bool, "", "";
        "StructuresPlus::DisableAbilityToPlaceTeleporterOnSaddles", "Disable Ability to Place Teleporter on Saddles", Kind::Bool, "", "";
        "StructuresPlus::DisableTransmitterPlacementOnSaddles", "Disable Transmitter Placement on Saddles", Kind::Bool, "", "";
        "StructuresPlus::TransmitterPickUpPreventionTimeInSeconds", "Transmitter Pick Up Prevention Time", ANY, "", "Seconds.";
        "StructuresPlus::DisableNeedMultipleTransmitter", "Disable Need Multiple Transmitter", Kind::Bool, "", "";
        "StructuresPlus::DisableTeleporterPowerRequirement", "Disable Teleporter Power Requirement", Kind::Bool, "", "";
        "StructuresPlus::DisableCrossTeamTeleport", "Disable Cross Team Teleport", Kind::Bool, "", "";
        "StructuresPlus::DisableTeleporterOnAbberation", "Disable Teleporter on Aberration", Kind::Bool, "", "";
        "StructuresPlus::PreventTransmitterPickup", "Prevent Transmitter Pickup", Kind::Bool, "", "";
        "StructuresPlus::AllowPersonalTeleporterInBossArena", "Allow Personal Teleporter in Boss Arena", Kind::Bool, "", "";
        "StructuresPlus::PreventTeleporterPickupAfterUse", "Prevent Teleporter Pickup after Use", Kind::Bool, "", "";
    }
    "Hatchery, Nanny and Vivarium" {
        "StructuresPlus::BeeHiveHoneyIntervalInSeconds", "Bee Hive Honey Interval", ANY, "", "Seconds.";
        "StructuresPlus::HatcheryIncubationMultiplier", "Hatchery Incubation Multiplier", ANY, "", "";
        "StructuresPlus::DisableHatcheryOviBonus", "Disable Hatchery Ovi Bonus", Kind::Bool, "", "";
        "StructuresPlus::NannyMaxImprint", "Nanny Max Imprint", ANY, "", "";
        "StructuresPlus::DisableNannyImprinting", "Disable Nanny Imprinting", Kind::Bool, "", "";
        "StructuresPlus::DisableVivariumPlacementOnSaddles", "Disable Vivarium Placement on Saddles", Kind::Bool, "", "";
        "StructuresPlus::RemovePowerRequirementFromVivarium", "Remove Power Requirement from Vivarium", Kind::Bool, "", "";
        "StructuresPlus::VivariumEggIntervalSeconds", "Vivarium Egg Interval", ANY, "", "Seconds.";
        "StructuresPlus::VivariumOviIntervalMultiplier", "Vivarium Ovi Interval Multiplier", ANY, "", "";
        "StructuresPlus::VivariumMaleEggChanceBonus", "Vivarium Male Egg Chance Bonus", ANY, "", "";
        "StructuresPlus::VivariumFemaleEggChance", "Vivarium Female Egg Chance", ANY, "", "";
        "StructuresPlus::NannyIntervalInSeconds", "Nanny Interval", ANY, "", "Seconds.";
        "StructuresPlus::NannyFeedingStartThreshold", "Nanny Feeding Start Threshold", ANY, "", "";
    }
    "Beds" {
        "StructuresPlus::BedCooldownTimeInSeconds", "Bed Cooldown Time", ANY, "", "Seconds.";
        "StructuresPlus::BunkBedCooldownTimeInSeconds", "Bunk Bed Cooldown Time", ANY, "", "Seconds.";
        "StructuresPlus::TekBedCooldownTimeInSeconds", "Tek Bed Cooldown Time", ANY, "", "Seconds.";
    }
    "Dino Scan and Multi-Tool" {
        "StructuresPlus::DisableDinoScan", "Disable Dino Scan", Kind::Bool, "", "";
        "StructuresPlus::DisableDinoScanDetails", "Disable Dino Scan Details", Kind::Bool, "", "";
        "StructuresPlus::DisableDinoScanMap", "Disable Dino Scan Map", Kind::Bool, "", "";
        "StructuresPlus::DisableDinoScanStats", "Disable Dino Scan Stats", Kind::Bool, "", "";
        "StructuresPlus::DisableMultiToolDinoKillMode", "Disable Multi Tool Dino Kill Mode", Kind::Bool, "", "";
        "StructuresPlus::DisableMultiToolDinoChibiMode", "Disable Multi Tool Dino Chibi Mode", Kind::Bool, "", "";
        "StructuresPlus::AllowMultiToolNeuterAll", "Allow Multi Tool Neuter All", Kind::Bool, "", "";
    }
    "Size" {
        "StructuresPlus::ReplicatorScaleMultiplier", "Replicator", ANY, "", "";
        "StructuresPlus::IndustrialForgeScaleMultiplier", "Industrial Forge", ANY, "", "";
        "StructuresPlus::GrinderScaleMultiplier", "Grinder", ANY, "", "";
    }
    "Tribe Limits" {
        "StructuresPlus::TribeCropPlotLimit", "Crop Plot", ANY, "", "0 is no limit.";
        "StructuresPlus::TribeGavagerLimit", "Gavager", ANY, "", "0 is no limit.";
        "StructuresPlus::TekAlarmTribeLimit", "Tek Alarm", ANY, "", "0 is no limit.";
        "StructuresPlus::AlarmPlateTribeLimit", "Alarm Plate", ANY, "", "0 is no limit.";
        "StructuresPlus::TribeTCULimit", "TCU", ANY, "", "0 is no limit.";
    }
    "Lists" {
        "StructuresPlus::ConverterBlacklist", "Converter Blacklist", Kind::Text, "", "Entries with commas between them.";
        "StructuresPlus::PullResourceAdditions", "Pull Resource Additions", Kind::Text, "", "Entries with commas between them.";
        "StructuresPlus::PullResourceRemovals", "Pull Resource Removals", Kind::Text, "", "Entries with commas between them.";
        "StructuresPlus::RemoveGrinderEngrams", "Remove Grinder Engrams", Kind::Text, "", "Entries with commas between them.";
        "StructuresPlus::GrinderBlacklist", "Grinder Blacklist", Kind::Text, "", "Entries with commas between them.";
        "StructuresPlus::MutatorModeBlacklist", "Mutator Mode Blacklist", Kind::Text, "", "Entries with commas between them.";
        "StructuresPlus::MutatorDinoBlacklist", "Mutator Dino Blacklist", Kind::Text, "", "Entries with commas between them.";
        "StructuresPlus::MultiToolBlacklist", "Multi Tool Blacklist", Kind::Text, "", "Entries with commas between them.";
        "StructuresPlus::OmniToolBlacklist", "Omni Tool Blacklist", Kind::Text, "", "Entries with commas between them.";
        "StructuresPlus::CloningChamberDinoMultipliers", "Cloning Chamber Dino Multipliers", Kind::Text, "", "Entries with commas between them.";
        "StructuresPlus::SPlusEngramWhitelist", "S+ Engram Whitelist", Kind::Text, "", "Entries with commas between them.";
        "StructuresPlus::EngramOverrideBlacklist", "Engram Override Blacklist", Kind::Text, "", "Entries with commas between them.";
        "StructuresPlus::AdvTransferItemBlacklist", "Adv Transfer Item Blacklist", Kind::Text, "", "Entries with commas between them.";
    }
};

/// In `GameUserSettings.ini`, section `[DinoStorage2]`. The names follow the keys.
pub const DINO_STORAGE: &[Setting] = settings! {
    "Trapping" {
        "DinoStorage2::AAExcludeClass", "AA Exclude Class", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::AAExcludeSource", "AA Exclude Source", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::BabyGrowthMultiplier", "Baby Growth Multiplier", ANY, "", "";
        "DinoStorage2::BabyInstantGrowth", "Baby Instant Growth", Kind::Bool, "", "";
        "DinoStorage2::CanTrapCorpse", "Can Trap Corpse", Kind::Bool, "", "";
        "DinoStorage2::CorpseRemovesImprint", "Corpse Removes Imprint", Kind::Bool, "", "";
        "DinoStorage2::CorpseResetsLevel", "Corpse Resets Level", Kind::Bool, "", "";
        "DinoStorage2::TrapHealth", "Trap Health", ANY, "", "";
        "DinoStorage2::TrapHurtTime", "Trap Hurt Time", ANY, "", "";
        "DinoStorage2::TrapTamedTime", "Trap Tamed Time", ANY, "", "";
        "DinoStorage2::TrapTamesFish", "Trap Tames Fish", Kind::Bool, "", "";
        "DinoStorage2::KeepTrapperEquipped", "Keep Trapper Equipped", Kind::Bool, "", "";
        "DinoStorage2::LootBagLifeSpan", "Loot Bag Life Span", ANY, "", "";
        "DinoStorage2::MutatorAllowMek", "Mutator Allow Mek", Kind::Bool, "", "";
        "DinoStorage2::MutatorAllowXeno", "Mutator Allow Xeno", Kind::Bool, "", "";
        "DinoStorage2::TrapNearBase", "Trap Near Base", ANY, "", "";
        "DinoStorage2::TrapNearTerminal", "Trap Near Terminal", ANY, "", "";
        "DinoStorage2::TrappingTribeLogs", "Trapping Tribe Logs", Kind::Bool, "", "";
    }
    "What Can Be Trapped" {
        "DinoStorage2::BuffsPreventTrapping", "Buffs Prevent Trapping", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::EquipmentBlacklist", "Equipment Blacklist", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::ExcludeAmphibious", "Exclude Amphibious", Kind::Bool, "", "";
        "DinoStorage2::ExcludeBaby", "Exclude Baby", Kind::Bool, "", "";
        "DinoStorage2::ExcludeBig", "Exclude Big", Kind::Bool, "", "";
        "DinoStorage2::ExcludeBoss", "Exclude Boss", Kind::Bool, "", "";
        "DinoStorage2::ExcludeBuffClass", "Exclude Buff Class", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::ExcludeBuffSource", "Exclude Buff Source", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::ExcludeClass", "Exclude Class", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::ExcludeCorrupted", "Exclude Corrupted", Kind::Bool, "", "";
        "DinoStorage2::ExcludeEnragedGiga", "Exclude Enraged Giga", Kind::Bool, "", "";
        "DinoStorage2::ExcludeFlyer", "Exclude Flyer", Kind::Bool, "", "";
        "DinoStorage2::ExcludeForeignPure", "Exclude Foreign Pure", Kind::Bool, "", "";
        "DinoStorage2::ExcludeImmobile", "Exclude Immobile", Kind::Bool, "", "";
        "DinoStorage2::ExcludeRaid", "Exclude Raid", Kind::Bool, "", "";
        "DinoStorage2::ExcludeRobot", "Exclude Robot", Kind::Bool, "", "";
        "DinoStorage2::ExcludeSource", "Exclude Source", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::ExcludeTag", "Exclude Tag", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::ExcludeTorped", "Exclude Torped", Kind::Bool, "", "";
        "DinoStorage2::ExcludeUnclaimed", "Exclude Unclaimed", Kind::Bool, "", "";
        "DinoStorage2::ExcludeWater", "Exclude Water", Kind::Bool, "", "";
        "DinoStorage2::IncludeBuffClass", "Include Buff Class", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::IncludeBuffSource", "Include Buff Source", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::IncludeClass", "Include Class", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::IncludeForeign", "Include Foreign", Kind::Bool, "", "";
        "DinoStorage2::IncludeSource", "Include Source", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::IncludeTag", "Include Tag", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::ItemsPreventTrapping", "Items Prevent Trapping", Kind::Text, "", "Entries with commas between them.";
    }
    "Death Auto Trap" {
        "DinoStorage2::DATBabifiesAdult", "Babifies Adult", Kind::Bool, "", "";
        "DinoStorage2::DATBabyOnly", "Baby Only", Kind::Bool, "", "";
        "DinoStorage2::DATDefaultsInactive", "Defaults Inactive", Kind::Bool, "", "";
        "DinoStorage2::DATDoTDeathOnly", "Do T Death Only", Kind::Bool, "", "";
        "DinoStorage2::DATGiveToPlayer", "Give to Player", Kind::Bool, "", "";
        "DinoStorage2::DATGiveToTerminal", "Give to Terminal", Kind::Bool, "", "";
        "DinoStorage2::DATStarvedOnly", "Starved Only", Kind::Bool, "", "";
        "DinoStorage2::DeathAutoTrap", "Death Auto Trap", Kind::Bool, "", "";
    }
    "Dropped on Trapping" {
        "DinoStorage2::DropCostume", "Drop Costume", Kind::Bool, "", "";
        "DinoStorage2::DropEquipment", "Drop Equipment", Kind::Bool, "", "";
        "DinoStorage2::DropHelmet", "Drop Helmet", Kind::Bool, "", "";
        "DinoStorage2::DropSaddle", "Drop Saddle", Kind::Bool, "", "";
        "DinoStorage2::DropWeapon", "Drop Weapon", Kind::Bool, "", "";
    }
    "Kept on Release" {
        "DinoStorage2::KeepAllyLookingStatus", "Keep Ally Looking Status", Kind::Bool, "", "";
        "DinoStorage2::KeepCuddleType", "Keep Cuddle Type", Kind::Bool, "", "";
        "DinoStorage2::KeepEnabledMatingStatus", "Keep Enabled Mating Status", Kind::Bool, "", "";
        "DinoStorage2::KeepForceTamedStatus", "Keep Force Tamed Status", Kind::Bool, "", "";
        "DinoStorage2::KeepIgnoreWhistleStatus", "Keep Ignore Whistle Status", Kind::Bool, "", "";
        "DinoStorage2::LockImprinter", "Lock Imprinter", Kind::Bool, "", "";
    }
    "Passive Effects" {
        "DinoStorage2::NoCombatTrap", "No Combat Trap", Kind::Bool, "", "";
        "DinoStorage2::PassiveCharge", "Passive Charge", ANY, "", "";
        "DinoStorage2::PassiveHP", "Passive HP", ANY, "", "";
        "DinoStorage2::PassiveStam", "Passive Stam", ANY, "", "";
        "DinoStorage2::PassiveWool", "Passive Wool", ANY, "", "";
        "DinoStorage2::PassiveXP", "Passive XP", ANY, "", "";
    }
    "Release" {
        "DinoStorage2::ReleaseIgnoreType", "Release Ignore Type", Kind::Bool, "", "";
        "DinoStorage2::ReleaseUseDefaults", "Release Use Defaults", Kind::Bool, "", "";
        "DinoStorage2::RemoveAllBuffs", "Remove All Buffs", Kind::Bool, "", "";
        "DinoStorage2::RemoveCloneTags", "Remove Clone Tags", Kind::Bool, "", "";
        "DinoStorage2::RemoveMutationCount", "Remove Mutation Count", Kind::Bool, "", "";
        "DinoStorage2::RemovePassiveCharge", "Remove Passive Charge", Kind::Bool, "", "";
        "DinoStorage2::RemovePassiveHP", "Remove Passive HP", Kind::Bool, "", "";
        "DinoStorage2::RemovePassiveStam", "Remove Passive Stam", Kind::Bool, "", "";
        "DinoStorage2::RemovePassiveWool", "Remove Passive Wool", Kind::Bool, "", "";
        "DinoStorage2::RemovePassiveXP", "Remove Passive XP", Kind::Bool, "", "";
        "DinoStorage2::RemoveTitanLoad", "Remove Titan Load", Kind::Bool, "", "";
        "DinoStorage2::RemoveTorpRecovery", "Remove Torp Recovery", Kind::Bool, "", "";
        "DinoStorage2::ReleaseTribeLogs", "Release Tribe Logs", Kind::Bool, "", "";
        "DinoStorage2::RequiredReleaseLevel", "Required Release Level", ANY, "", "";
        "DinoStorage2::RequireOwnership", "Require Ownership", Kind::Bool, "", "";
        "DinoStorage2::RequireTribeRanks", "Require Tribe Ranks", Kind::Bool, "", "";
    }
    "Revival and Sickness" {
        "DinoStorage2::RevivalHealth", "Revival Health", ANY, "", "";
        "DinoStorage2::SicknessFromBase", "Sickness from Base", ANY, "", "";
        "DinoStorage2::SicknessFromTerminal", "Sickness from Terminal", ANY, "", "";
        "DinoStorage2::SicknessIgnoreBaby", "Sickness Ignore Baby", Kind::Bool, "", "";
        "DinoStorage2::SicknessPreventsRelease", "Sickness Prevents Release", Kind::Bool, "", "";
        "DinoStorage2::SoulSicknessCooldown", "Soul Sickness Cooldown", ANY, "", "";
        "DinoStorage2::SoulSicknessDamage", "Soul Sickness Damage", ANY, "", "";
        "DinoStorage2::SoulSicknessDuration", "Soul Sickness Duration", ANY, "", "";
        "DinoStorage2::TorpRecovery", "Torp Recovery", ANY, "", "";
        "DinoStorage2::UseCryoNerf", "Use Cryo Nerf", Kind::Bool, "", "";
        "DinoStorage2::UseCryoSickness", "Use Cryo Sickness", Kind::Bool, "", "";
    }
    "Where Creatures Can Be Released" {
        "DinoStorage2::AllowBossArenaRelease", "Allow Boss Arena Release", Kind::Bool, "", "";
        "DinoStorage2::AllowBossCaveRelease", "Allow Boss Cave Release", Kind::Bool, "", "";
        "DinoStorage2::AllowMissionAreaRelease", "Allow Mission Area Release", Kind::Bool, "", "";
        "DinoStorage2::ConvertClass", "Convert Class", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::EnemyStructureRange", "Enemy Structure Range", ANY, "", "";
        "DinoStorage2::IgnoreEnemyStructures", "Ignore Enemy Structures", Kind::Bool, "", "";
        "DinoStorage2::IgnoreSpatialCheck", "Ignore Spatial Check", Kind::Bool, "", "";
        "DinoStorage2::IsBaseIfLinkedStructures", "Is Base If Linked Structures", ANY, "", "";
        "DinoStorage2::PreventAllCaveRelease", "Prevent All Cave Release", Kind::Bool, "", "";
        "DinoStorage2::PreventCaveRelease", "Prevent Cave Release", Kind::Bool, "", "";
        "DinoStorage2::NoBossArenaTrap", "No Boss Arena Trap", Kind::Bool, "", "";
        "DinoStorage2::ReleaseConsumesTrapper", "Release Consumes Trapper", Kind::Bool, "", "";
        "DinoStorage2::ReleaseNearBase", "Release Near Base", ANY, "", "";
        "DinoStorage2::ReleaseNearTerminal", "Release Near Terminal", ANY, "", "";
        "DinoStorage2::ReleasePreventDupeID", "Release Prevent Dupe ID", Kind::Bool, "", "";
    }
    "Soul Terminal" {
        "DinoStorage2::BasicTerminal", "Basic Terminal", Kind::Bool, "", "";
        "DinoStorage2::PrimitiveTerminal", "Primitive Terminal", Kind::Bool, "", "";
        "DinoStorage2::SoulTerminalStackSize", "Soul Terminal Stack Size", ANY, "", "";
        "DinoStorage2::SoulTerminalWeight", "Soul Terminal Weight", ANY, "", "";
        "DinoStorage2::DisableTerminalPickup", "Disable Terminal Pickup", Kind::Bool, "", "";
        "DinoStorage2::TerminalExcludeAllPlatforms", "Terminal Exclude All Platforms", Kind::Bool, "", "";
        "DinoStorage2::TerminalExcludeDinoPlatforms", "Terminal Exclude Dino Platforms", Kind::Bool, "", "";
        "DinoStorage2::TerminalExcludeFlyerPlatforms", "Terminal Exclude Flyer Platforms", Kind::Bool, "", "";
        "DinoStorage2::TerminalExcludeNonFlyerPlatforms", "Terminal Exclude Non Flyer Platforms", Kind::Bool, "", "";
        "DinoStorage2::TerminalExcludePlatforms", "Terminal Exclude Platforms", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::TerminalExcludeVehiclePlatforms", "Terminal Exclude Vehicle Platforms", Kind::Bool, "", "";
        "DinoStorage2::TerminalIncludePlatforms", "Terminal Include Platforms", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::TerminalTribeLimit", "Terminal Tribe Limit", ANY, "", "";
        "DinoStorage2::TerminalProximityLimit", "Terminal Proximity Limit", ANY, "", "";
        "DinoStorage2::TerminalProximityRange", "Terminal Proximity Range", ANY, "", "";
        "DinoStorage2::DisableTerminalPinCodes", "Disable Terminal Pin Codes", Kind::Bool, "", "";
        "DinoStorage2::DisableTerminalTransfer", "Disable Terminal Transfer", Kind::Bool, "", "";
        "DinoStorage2::GhostTerminal", "Ghost Terminal", Kind::Bool, "", "";
        "DinoStorage2::GodlyTerminal", "Godly Terminal", Kind::Bool, "", "";
        "DinoStorage2::LockTerminalMesh", "Lock Terminal Mesh", Kind::Bool, "", "";
        "DinoStorage2::TerminalExcludeItems", "Terminal Exclude Items", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::TerminalHealth", "Terminal Health", ANY, "", "";
        "DinoStorage2::TerminalOnlyAllowItems", "Terminal Only Allow Items", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::TerminalRaidPurge", "Terminal Raid Purge", Kind::Bool, "", "";
        "DinoStorage2::TerminalSlots", "Terminal Slots", ANY, "", "";
        "DinoStorage2::UnlockGhostTerminal", "Unlock Ghost Terminal", Kind::Bool, "", "";
        "DinoStorage2::UnlockTributeTerminal", "Unlock Tribute Terminal", Kind::Bool, "", "";
        "DinoStorage2::VaultTerminal", "Vault Terminal", Kind::Bool, "", "";
    }
    "Newborns" {
        "DinoStorage2::AmmolessNewbornAutoTrap", "Ammoless Newborn Auto Trap", Kind::Bool, "", "";
        "DinoStorage2::DisableNewbornAutoTrap", "Disable Newborn Auto Trap", Kind::Bool, "", "";
        "DinoStorage2::NATAnyUnclaimed", "NAT Any Unclaimed", Kind::Bool, "", "";
        "DinoStorage2::NewbornAutoTrapRecovery", "Newborn Auto Trap Recovery", Kind::Bool, "", "";
        "DinoStorage2::NewbornAutoTrapTribeLimit", "Newborn Auto Trap Tribe Limit", ANY, "", "";
    }
    "Terminal Automation" {
        "DinoStorage2::AutomationFuelCounter", "Automation Fuel Counter", ANY, "", "";
        "DinoStorage2::AutomationItemBlacklist", "Automation Item Blacklist", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::DistributeFertilizerRange", "Distribute Fertilizer Range", ANY, "", "";
        "DinoStorage2::DistributePelletRange", "Distribute Pellet Range", ANY, "", "";
        "DinoStorage2::EnableAllGeneration", "Enable All Generation", Kind::Bool, "", "";
        "DinoStorage2::EnableEggGeneration", "Enable Egg Generation", Kind::Bool, "", "";
        "DinoStorage2::EnableFertEggCollection", "Enable Fert Egg Collection", Kind::Bool, "", "";
        "DinoStorage2::EnableFruitSeeding", "Enable Fruit Seeding", Kind::Bool, "", "";
        "DinoStorage2::EnableHoneyGeneration", "Enable Honey Generation", Kind::Bool, "", "";
        "DinoStorage2::EnableIncubation", "Enable Incubation", Kind::Bool, "", "";
        "DinoStorage2::EnableMiscPoopGeneration", "Enable Misc Poop Generation", Kind::Bool, "", "";
        "DinoStorage2::EnablePassiveGeneration", "Enable Passive Generation", Kind::Bool, "", "";
        "DinoStorage2::EnablePoopConversion", "Enable Poop Conversion", Kind::Bool, "", "";
        "DinoStorage2::EnablePoopGeneration", "Enable Poop Generation", Kind::Bool, "", "";
        "DinoStorage2::EnableWoolGeneration", "Enable Wool Generation", Kind::Bool, "", "";
        "DinoStorage2::IncubationMultiplier", "Incubation Multiplier", ANY, "", "";
        "DinoStorage2::OviBonusMultiplier", "Ovi Bonus Multiplier", ANY, "", "";
        "DinoStorage2::PickUpableEggsOnly", "Pick Upable Eggs Only", Kind::Bool, "", "";
        "DinoStorage2::PoopConvertSpeed", "Poop Convert Speed", ANY, "", "";
        "DinoStorage2::TerminalAutomationFuel", "Terminal Automation Fuel", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::TerminalCheckInterval", "Terminal Check Interval", ANY, "", "";
        "DinoStorage2::TerminalEggMultiplier", "Terminal Egg Multiplier", ANY, "", "";
        "DinoStorage2::TerminalHoneyMultiplier", "Terminal Honey Multiplier", ANY, "", "";
        "DinoStorage2::TerminalMiscPoopMultiplier", "Terminal Misc Poop Multiplier", ANY, "", "";
        "DinoStorage2::TerminalNeedsPower", "Terminal Needs Power", Kind::Bool, "", "";
        "DinoStorage2::TerminalPassiveMultiplier", "Terminal Passive Multiplier", ANY, "", "";
        "DinoStorage2::TerminalPoopMultiplier", "Terminal Poop Multiplier", ANY, "", "";
        "DinoStorage2::TerminalWoolMultiplier", "Terminal Wool Multiplier", ANY, "", "";
    }
    "Soul Traps" {
        "DinoStorage2::SoulTrapDelay", "Soul Trap Delay", ANY, "", "";
        "DinoStorage2::SoulTrapStackSize", "Soul Trap Stack Size", ANY, "", "";
        "DinoStorage2::SoulTrapWeight", "Soul Trap Weight", ANY, "", "";
        "DinoStorage2::SoulTrapThrowRange", "Soul Trap Throw Range", ANY, "", "";
        "DinoStorage2::PreventSoulTrapRidingEquip", "Prevent Soul Trap Riding Equip", Kind::Bool, "", "";
    }
    "Souls" {
        "DinoStorage2::DestroyXP", "Destroy XP", ANY, "", "";
        "DinoStorage2::PreventUpload", "Prevent Upload", Kind::Bool, "", "";
        "DinoStorage2::RemoveDestroyXP", "Remove Destroy XP", Kind::Bool, "", "";
        "DinoStorage2::SoulChargeRate", "Soul Charge Rate", ANY, "", "";
        "DinoStorage2::SoulDecayTime", "Soul Decay Time", ANY, "", "";
        "DinoStorage2::SoulDragWeight", "Soul Drag Weight", ANY, "", "";
        "DinoStorage2::SoulMaxWeight", "Soul Max Weight", ANY, "", "";
        "DinoStorage2::SoulMinWeight", "Soul Min Weight", ANY, "", "";
    }
    "Soul Gun" {
        "DinoStorage2::SoulGunWeight", "Soul Gun Weight", ANY, "", "";
        "DinoStorage2::AmmolessSoulGun", "Ammoless Soul Gun", Kind::Bool, "", "";
        "DinoStorage2::LootPullAnyTeam", "Loot Pull Any Team", Kind::Bool, "", "";
        "DinoStorage2::LootPullMaxWeight", "Loot Pull Max Weight", ANY, "", "";
        "DinoStorage2::PreventLootPull", "Prevent Loot Pull", Kind::Bool, "", "";
        "DinoStorage2::PreventSoulGunRidingEquip", "Prevent Soul Gun Riding Equip", Kind::Bool, "", "";
        "DinoStorage2::SoulGunFireDelay", "Soul Gun Fire Delay", ANY, "", "";
        "DinoStorage2::SoulGunRange", "Soul Gun Range", ANY, "", "";
    }
    "Soul Finder" {
        "DinoStorage2::SoulFinderWeight", "Soul Finder Weight", ANY, "", "";
        "DinoStorage2::DisableFinderPull", "Disable Finder Pull", Kind::Bool, "", "";
        "DinoStorage2::FinderRange", "Finder Range", ANY, "", "";
    }
    "Recovery" {
        "DinoStorage2::DisableRecovery", "Disable Recovery", Kind::Bool, "", "";
        "DinoStorage2::RecoveryFileLimit", "Recovery File Limit", ANY, "", "";
        "DinoStorage2::RepDataSize", "Rep Data Size", ANY, "", "";
        "DinoStorage2::RepDataRate", "Rep Data Rate", ANY, "", "";
    }
    "Other" {
        "DinoStorage2::ClampItemStats", "Clamp Item Stats", Kind::Bool, "", "";
        "DinoStorage2::ItemStatClamps[0]", "Item Stat Limit 0", ANY, "", "";
        "DinoStorage2::ItemStatClamps[1]", "Item Stat Limit 1", ANY, "", "";
        "DinoStorage2::ItemStatClamps[2]", "Item Stat Limit 2", ANY, "", "";
        "DinoStorage2::ItemStatClamps[3]", "Item Stat Limit 3", ANY, "", "";
        "DinoStorage2::ItemStatClamps[4]", "Item Stat Limit 4", ANY, "", "";
        "DinoStorage2::ItemStatClamps[5]", "Item Stat Limit 5", ANY, "", "";
        "DinoStorage2::ItemStatClamps[7]", "Item Stat Limit 7", ANY, "", "";
        "DinoStorage2::CryoCooldownImmunity", "Cryo Cooldown Immunity", Kind::Bool, "", "";
        "DinoStorage2::DisableAdminMode", "Disable Admin Mode", Kind::Bool, "", "";
        "DinoStorage2::DisableAutoConvertClass", "Disable Auto Convert Class", Kind::Bool, "", "";
        "DinoStorage2::DisableStarterSouls", "Disable Starter Souls", Kind::Bool, "", "";
        "DinoStorage2::PreventOfflineMatingInterval", "Prevent Offline Mating Interval", ANY, "", "";
        "DinoStorage2::ServerStartDestroyNewborns", "Server Start Destroy Newborns", Kind::Bool, "", "";
        "DinoStorage2::ServerStartRemoveBuffClass", "Server Start Remove Buff Class", Kind::Text, "", "Entries with commas between them.";
        "DinoStorage2::UnlockHairAndEmotes", "Unlock Hair and Emotes", Kind::Bool, "", "";
    }
    "Destroyed on Release" {
        "DinoStorage2::ReleaseDestroyCostume", "Release Destroy Costume", Kind::Bool, "", "";
        "DinoStorage2::ReleaseDestroyEquipment", "Release Destroy Equipment", Kind::Bool, "", "";
        "DinoStorage2::ReleaseDestroyHelmet", "Release Destroy Helmet", Kind::Bool, "", "";
        "DinoStorage2::ReleaseDestroySaddle", "Release Destroy Saddle", Kind::Bool, "", "";
        "DinoStorage2::ReleaseDestroyWeapon", "Release Destroy Weapon", Kind::Bool, "", "";
    }
};
