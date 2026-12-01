//! The MCP server window (File > MCP server): turns the server on or off and sets where it
//! listens and its token. Nothing changes until Apply.

use crate::editor::EditorState;
use crate::i18n::Message;
use crate::mcp::HttpOptions;
use crate::settings::McpSettings;

use super::{theme, UiRequest};

/// What the window edits, and how the server stands.
#[derive(Debug, Clone, Default)]
pub struct McpPanel {
    pub open: bool,
    pub enabled: bool,
    pub bind: String,
    /// As typed, so a wrong number can be shown before Apply.
    pub port: String,
    pub token: String,
    /// The endpoint while the server runs.
    pub running: Option<String>,
    /// Why the last start failed.
    pub error: Option<String>,
}

impl McpPanel {
    /// Shows `settings` in the fields.
    pub fn load(&mut self, settings: &McpSettings) {
        self.enabled = settings.enabled;
        self.bind = settings.bind.clone();
        self.port = settings.port.to_string();
        self.token = settings.token.clone();
    }

    /// The settings the fields hold, if the port is a number.
    pub fn draft(&self) -> Option<McpSettings> {
        let port = self.port.trim().parse::<u16>().ok().filter(|port| *port != 0)?;
        Some(McpSettings { enabled: self.enabled, bind: self.bind.trim().to_owned(), port, token: self.token.trim().to_owned() })
    }
}

pub fn show(ctx: &egui::Context, state: &mut EditorState, requests: &mut Vec<UiRequest>) {
    let language = state.language();
    let mut open = state.ui.mcp.open;
    egui::Window::new(language.t(Message::McpTitle)).id(egui::Id::unique("mcp-settings")).open(&mut open).collapsible(false).resizable(false).pivot(egui::Align2::CENTER_CENTER).default_pos(ctx.content_rect().center()).show(ctx, |ui| {
        let panel = &mut state.ui.mcp;
        ui.checkbox(&mut panel.enabled, language.t(Message::McpEnabled));
        egui::Grid::new("mcp-fields").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
            ui.label(language.t(Message::McpBind));
            ui.add(egui::TextEdit::singleline(&mut panel.bind).desired_width(180.0));
            ui.end_row();
            ui.label(language.t(Message::McpPort));
            ui.add(egui::TextEdit::singleline(&mut panel.port).desired_width(80.0));
            ui.end_row();
            ui.label(language.t(Message::McpToken));
            ui.add(egui::TextEdit::singleline(&mut panel.token).password(true).desired_width(180.0));
            ui.end_row();
        });
        let draft = panel.draft();
        match draft.as_ref().map(|draft| HttpOptions::parse(&draft.bind, draft.port, &draft.token)) {
            None => {
                ui.colored_label(theme::refused(), language.t(Message::McpBadPort));
            }
            Some(Err(message)) => {
                ui.colored_label(theme::refused(), message);
            }
            Some(Ok(options)) if options.open_to_network() => {
                ui.colored_label(theme::refused(), language.t(Message::McpOpenWarning));
            }
            Some(Ok(_)) => {}
        }
        ui.separator();
        match (&panel.running, &panel.error) {
            (Some(url), _) => {
                ui.label(language.t(Message::McpRunning(url.clone())));
                ui.label(language.t(Message::McpClientHint));
                let token = panel.token.trim();
                let header = if token.is_empty() { String::new() } else { format!(" --header \"Authorization: Bearer {token}\"") };
                let mut command = format!("claude mcp add --transport http gpufx {url}{header}");
                ui.add(egui::TextEdit::singleline(&mut command).desired_width(f32::INFINITY).font(egui::TextStyle::Monospace));
            }
            (None, Some(error)) => {
                ui.colored_label(theme::refused(), language.t(Message::McpFailed(error.clone())));
            }
            (None, None) => {
                ui.label(language.t(Message::McpOff));
            }
        }
        ui.separator();
        let valid = draft.as_ref().is_some_and(|draft| HttpOptions::parse(&draft.bind, draft.port, &draft.token).is_ok());
        if ui.add_enabled(valid, egui::Button::new(language.t(Message::Apply))).clicked() {
            requests.push(UiRequest::ApplyMcpSettings);
        }
    });
    state.ui.mcp.open = open;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fields_give_back_the_settings_and_a_bad_port_gives_none() {
        let mut panel = McpPanel::default();
        let settings = McpSettings { enabled: true, bind: "0.0.0.0".to_owned(), port: 50000, token: "t".to_owned() };
        panel.load(&settings);
        assert_eq!(panel.draft(), Some(settings));
        for port in ["", "0", "70000", "x"] {
            panel.port = port.to_owned();
            assert_eq!(panel.draft(), None, "{port}");
        }
    }
}
