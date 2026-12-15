use crate::ItemStackTemplate;
use crate::advancement::Advancement;
use serde::{Deserialize, Serialize};
use std::io::Write;
use steel_utils::Identifier;
use steel_utils::codec::VarInt;
use steel_utils::serial::WriteTo;
use steel_utils::translations::{
    CHAT_TYPE_ADVANCEMENT_CHALLENGE, CHAT_TYPE_ADVANCEMENT_GOAL, CHAT_TYPE_ADVANCEMENT_TASK,
};
use text_components::TextComponent;
use text_components::format::Color;
use text_components::translation::Translation;

#[derive(Debug, Default)]
pub struct DisplayInfo {
    pub title: TextComponent,
    pub description: TextComponent,
    pub icon: ItemStackTemplate,
    pub background: Option<Identifier>,
    pub frame_type: AdvancementType,
    pub show_toast: bool,
    pub announce_chat: bool,
    pub hidden: bool,
}

impl DisplayInfo {
    #[must_use]
    pub const fn has_background(&self) -> bool {
        self.background.is_some()
    }
}

impl WriteTo for DisplayInfo {
    /// Serializes this display info using MC 26.3's `DisplayInfo.STREAM_CODEC`
    /// wire layout. Node `(x, y)` coordinates were moved out of `DisplayInfo`
    /// into `PositionedAdvancement.STREAM_CODEC` in MC 26.3.
    fn write(&self, writer: &mut impl Write) -> std::io::Result<()> {
        self.title.write(writer)?;
        self.description.write(writer)?;
        self.icon.write(writer)?;
        VarInt(self.frame_type as i32).write(writer)?;
        let flags = i32::from(self.has_background())
            | i32::from(self.show_toast) << 1
            | i32::from(self.hidden) << 2;
        flags.write(writer)?;
        if let Some(background) = &self.background {
            background.write(writer)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AdvancementType {
    #[default]
    Task,
    Challenge,
    Goal,
}

impl AdvancementType {
    #[must_use]
    fn get_translated_text(&self) -> &Translation<2usize> {
        match self {
            Self::Task => &CHAT_TYPE_ADVANCEMENT_TASK,
            Self::Challenge => &CHAT_TYPE_ADVANCEMENT_CHALLENGE,
            Self::Goal => &CHAT_TYPE_ADVANCEMENT_GOAL,
        }
    }

    #[must_use]
    pub const fn color(&self) -> Color {
        match self {
            Self::Task => Color::Green,
            Self::Challenge => Color::DarkPurple,
            Self::Goal => Color::Green,
        }
    }

    #[must_use]
    pub fn create_announcement(
        &self,
        advancement: &Advancement,
        player_name: TextComponent,
    ) -> TextComponent {
        TextComponent::translated(
            self.get_translated_text()
                .message([player_name, advancement.name()]),
        )
    }
}

impl WriteTo for AdvancementType {
    fn write(&self, writer: &mut impl Write) -> std::io::Result<()> {
        VarInt(*self as i32).write(writer)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use steel_utils::Identifier;
    use steel_utils::codec::VarInt;
    use steel_utils::serial::{ReadFrom, WriteTo};
    use text_components::TextComponent;
    use text_components::format::Color;

    use super::{AdvancementType, DisplayInfo};
    use crate::{ItemStackTemplate, init_vanilla_registry, vanilla_items};

    #[test]
    fn advancement_type_colors_and_discriminants_match_vanilla() {
        assert_eq!(AdvancementType::Task.color(), Color::Green);
        assert_eq!(AdvancementType::Goal.color(), Color::Green);
        assert_eq!(AdvancementType::Challenge.color(), Color::DarkPurple);

        for (kind, expected_id) in [
            (AdvancementType::Task, 0),
            (AdvancementType::Challenge, 1),
            (AdvancementType::Goal, 2),
        ] {
            let mut buf = Vec::new();
            kind.write(&mut buf).expect("frame type writes");
            let id = VarInt::read(&mut Cursor::new(buf.as_slice())).expect("frame reads");
            assert_eq!(id.0, expected_id);
        }
    }

    #[test]
    fn display_info_flags_encode_in_vanilla_26_3_order_without_xy() {
        init_vanilla_registry();

        let info = DisplayInfo {
            title: TextComponent::plain("Root"),
            description: TextComponent::plain("Start"),
            icon: ItemStackTemplate::new(&vanilla_items::GRASS_BLOCK),
            background: Some(Identifier::vanilla_static(
                "gui/advancements/backgrounds/stone",
            )),
            frame_type: AdvancementType::Goal,
            show_toast: true,
            announce_chat: false,
            hidden: true,
        };
        assert!(info.has_background());

        let mut buf = Vec::new();
        info.write(&mut buf).expect("display info writes");

        let mut cursor = Cursor::new(buf.as_slice());
        let _title = TextComponent::read(&mut cursor).expect("title reads");
        let _desc = TextComponent::read(&mut cursor).expect("desc reads");
        let _icon = ItemStackTemplate::read(&mut cursor).expect("icon reads");
        assert_eq!(VarInt::read(&mut cursor).expect("frame reads").0, 2);
        let flags = i32::read(&mut cursor).expect("flags read");
        assert_eq!(flags, 0b111);
        let bg = Identifier::read(&mut cursor).expect("background reads");
        assert_eq!(
            bg,
            Identifier::vanilla_static("gui/advancements/backgrounds/stone")
        );
        assert_eq!(
            cursor.position(),
            buf.len() as u64,
            "MC 26.3 DisplayInfo must not encode x/y coordinates"
        );
    }
}
