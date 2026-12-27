import argparse
from pathlib import Path

from shots import arguments, reply, session, tool


def main():
    args = arguments(argparse.ArgumentParser())
    responses = [
        tool("I'll pause while the preview renders.", "sleep 10"),
        reply("The preview is here. The composer is clear of the main text."),
    ]
    with session(args, responses) as (pane, _):
        image = Path(pane.ctl("shot", "preview")["png"])
        pane.send("Wait for the next preview before reviewing the layout.")
        pane.wait_rpc("tool_execution_start")
        pane.ctl("key", "Escape")
        pane.wait_rpc("abort", "agent_end")
        pane.ctl("expect-node", ".sf-work-label:not(.sf-fx-shimmer)")
        print("Eukhe acknowledged the interruption and ended the turn.")
        pane.drop_image(image)
        pane.send()
        pane.wait_rpc("prompt", "agent_start", "agent_end")
        print("Eukhe accepted and finished the next turn after a file drop and Enter.")


if __name__ == "__main__":
    main()
