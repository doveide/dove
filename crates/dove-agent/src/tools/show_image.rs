//! `show_image`: show an image file to the user in the chat.

use dove_agent_model::ImageSource;
use dove_llm::{Json, ToolSpec};
use serde_json::json;

use super::{
    Tier, Tool, ToolCx, ToolDetails, ToolOutput, ToolTier,
    image::{ShownImage, load_image},
    util,
};

const DESCRIPTION: &str = "Shows an image file (PNG, JPEG, GIF or WebP) to the user in the chat, with an \
optional caption. Use it to present a result the user should see: a rendered chart, a generated \
picture, a screenshot. It does not show you the image; `read` the file for that.";

pub struct ShowImageTool;

impl Tool for ShowImageTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "show_image".into(),
            description: DESCRIPTION.into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "The image file" },
                    "caption": { "type": "string", "description": "One line shown under the image" }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            strict: false,
        }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Read, override_reason: None }
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        let Some(raw) = util::str_arg(&args, "path").map(str::trim).filter(|path| !path.is_empty()) else {
            return util::err("path is required.");
        };
        let caption = util::str_arg(&args, "caption").map(str::trim).filter(|c| !c.is_empty()).map(str::to_owned);
        let path = cx.resolve(raw);
        let image = match load_image(&path) {
            Ok(image) => image,
            Err(error) => return util::err(error),
        };
        let display = util::display_path(cx.cwd, &path);
        let mut output = util::ok(format!("Showed {display} ({}×{}) in the chat.", image.width, image.height));
        output.details = ToolDetails {
            locations: vec![path.clone()],
            images: vec![ShownImage { path, caption, width: image.width, height: image.height, source: ImageSource::File }],
            ..ToolDetails::default()
        };
        output
    }
}

#[cfg(test)]
mod tests {
    use dove_llm::Content;

    use super::*;
    use crate::tools::{image::tests::tiny_png, testing::Harness};

    #[test]
    fn shows_the_image_without_sending_it() {
        let harness = Harness::new();
        harness.write_bytes("chart.png", &tiny_png(4, 2));
        let output = harness.run(&ShowImageTool, json!({ "path": "chart.png", "caption": "Latency" }));
        assert!(!output.is_error, "{}", harness.text(&output));
        assert!(output.content.iter().all(|block| !matches!(block, Content::Image { .. })));
        let shown = &output.details.images[0];
        assert_eq!((shown.width, shown.height, shown.source), (4, 2, ImageSource::File));
        assert_eq!(shown.caption.as_deref(), Some("Latency"));
        assert_eq!(shown.path, harness.path("chart.png"));

        let missing = harness.run(&ShowImageTool, json!({ "path": "nope.png" }));
        assert!(missing.is_error);
        harness.write_file("notes.txt", "hi");
        assert!(harness.run(&ShowImageTool, json!({ "path": "notes.txt" })).is_error);
    }
}
