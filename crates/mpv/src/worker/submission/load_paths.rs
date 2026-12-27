//! Anchor local playlist entries before submitting the first native command.
use riina_core::{Command, CommandPlan, media_reference::absolute_playback_reference};
use std::borrow::Cow;

pub(super) fn resolve(command: &Command, mut plan: CommandPlan) -> Result<CommandPlan, String> {
    // A user's native command keeps mpv's own argument semantics.
    if matches!(command, Command::MpvInputAction(_) | Command::PluginMpv(_)) {
        return Ok(plan);
    }
    // On Unix mpv can trust an inherited PWD even when the launcher changed
    // directories. Resolve against the same working directory as M3U8 export.
    for args in &mut plan.commands {
        if let [verb, path, ..] = args.as_mut_slice()
            && verb == "loadfile"
            && let Cow::Owned(absolute) = absolute_playback_reference(path)
                .map_err(|error| format!("Could not resolve the media path: {error}"))?
        {
            *path = absolute;
        }
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use riina_core::Playback;

    #[test]
    fn replacement_and_appends_use_the_process_directory() {
        let local = "clips/Un été #1.mkv";
        let absolute = std::path::absolute(local).unwrap();
        let url = "https://example.invalid/movie?sig=A%2fb+Z";
        let inputs = [local, url, "-", "/absolute/clip.mkv", local];
        let command = Command::OpenFiles(inputs.map(str::to_owned).into());
        let plan = resolve(&command, command.plan(&Playback::default()).unwrap()).unwrap();
        let loads: Vec<_> = plan
            .commands
            .iter()
            .filter(|args| args[0] == "loadfile")
            .map(|args| (args[1].as_str(), args[2].as_str()))
            .collect();
        let expected = absolute.to_str().unwrap();
        assert_eq!(
            loads,
            [
                (expected, "replace"),
                (url, "append"),
                ("-", "append"),
                ("/absolute/clip.mkv", "append"),
                (expected, "append"),
            ]
        );
    }

    #[test]
    fn resume_preserves_start_position_and_other_arguments() {
        let command = Command::LoadAtPosition {
            path: "episode.mkv".into(),
            position: 3.5,
        };
        let plan = command.plan(&Playback::default()).unwrap();
        let mut expected = plan.commands.clone();
        let load = expected
            .iter_mut()
            .find(|args| args[0] == "loadfile")
            .unwrap();
        load[1] = std::path::absolute("episode.mkv")
            .unwrap()
            .to_str()
            .unwrap()
            .into();
        assert_eq!(resolve(&command, plan).unwrap().commands, expected);
    }
}
