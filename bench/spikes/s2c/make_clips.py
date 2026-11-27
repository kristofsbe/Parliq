#!/usr/bin/env python3
"""S2c fixture set: writes clips.json (terms, sentences, voices) and, with --say, renders
every clip with macOS `say` to 16 kHz mono 16-bit WAVs (run on mini-m4).

The term list and every sounds-like spelling were written before any model output was
seen, so the cleanup-side numbers aren't tuned to the misses.

  python3 make_clips.py                      # rewrite clips.json
  python3 make_clips.py --say <out-dir>      # on macOS: render the WAVs
"""
import json, os, subprocess, sys

TERMS = [
    {"canonical": "Parliq", "sounds_like": ["par lick", "parlick", "par leek"]},
    {"canonical": "Omarchy", "sounds_like": ["oh marky", "o marchy", "omarky"]},
    {"canonical": "Hyprland", "sounds_like": ["hyper land", "hyperland"]},
    {"canonical": "Glaido", "sounds_like": ["glide oh", "glado", "glaydo"]},
    {"canonical": "GPUI", "sounds_like": ["g p u i", "gpu i"]},
    {"canonical": "T3 Code", "typed": "t3code", "sounds_like": ["t three code", "tea three code"]},
    {"canonical": "Schockaert", "sounds_like": ["shock art", "shockart"]},
    {"canonical": "Nemotron", "sounds_like": ["nemo tron", "nemitron"]},
    {"canonical": "Kristof", "sounds_like": ["kristoff", "christoph"]},
    {"canonical": "Ghostty", "sounds_like": ["ghosty", "ghost tea"]},
    {"canonical": "Tailscale", "sounds_like": ["tail scale"]},
    {"canonical": "Omakub", "sounds_like": ["oma cube", "omacube"]},
]

# (reference text, text given to `say` if different)
WITH_TERMS = [
    ("I pushed the new Parliq build this morning.", None),
    ("Parliq pastes the text into the focused app.", None),
    ("Can you open Parliq and check the history tab?", None),
    ("My desktop runs Omarchy on an old Ryzen box.", None),
    ("The Omarchy theme switched to a darker palette.", None),
    ("Hyprland crashed again after the update.", None),
    ("I moved the window rules into the Hyprland config.", None),
    ("Glaido was the first dictation app I tried.", None),
    ("Ask Glaido and Parliq the same question.", None),
    ("The editor is built on GPUI these days.", "The editor is built on G P U I these days."),
    ("We dropped GPUI for the overlay.", "We dropped G P U I for the overlay."),
    ("I left a comment in T3 Code about the thread.", None),
    ("T3 Code shows every agent thread in one window.", None),
    ("Please send the invoice to Kristof Schockaert.", None),
    ("Mister Schockaert signed the lease yesterday.", None),
    ("Kristof will review the pull request tonight.", None),
    ("Nemotron runs on the neural engine now.", None),
    ("The Nemotron encoder takes about ninety milliseconds.", None),
    ("Open a new tab in Ghostty and run the tests.", None),
    ("Ghostty renders the terminal on the GPU.", None),
    ("The mini is only reachable over Tailscale.", None),
    ("Tailscale gave the laptop a new address.", None),
    ("Omakub sets up a fresh Ubuntu machine.", None),
    ("I compared Omakub and Omarchy last week.", None),
    ("Parliq should never lose the first word.", None),
    ("Hyprland and Ghostty both need the new config.", None),
    ("Kristof prefers Nemotron for English.", None),
    ("Glaido costs money, Parliq is free.", None),
    ("Restart Tailscale before you SSH into the mini.", None),
    ("We tested GPUI and Rune side by side.", "We tested G P U I and Rune side by side."),
]

# No term; several sit close to one (parked/parlor, monarch, Christopher, hyperactive,
# ghost, tail, scale, glided, Nemo, code) to provoke false insertions.
TERM_FREE = [
    "I parked the car near the library.",
    "The park was closed for the holiday.",
    "Let's meet at the coffee shop at noon.",
    "Christopher sent the report on Friday.",
    "The hyperactive puppy ran across the lawn.",
    "Our ghost story kept the kids awake.",
    "The tail of the comet was visible last night.",
    "Please scale the image down to half size.",
    "I glided across the ice without falling.",
    "We need more memory on the build server.",
    "The marketing team approved the new logo.",
    "Turn left at the second traffic light.",
    "My sister moved to Amsterdam last year.",
    "Can you send me the slides before the meeting?",
    "The weather forecast says it will rain tomorrow.",
    "I forgot my umbrella at the office.",
    "The code review took longer than expected.",
    "Three people joined the call late.",
    "Let's grab lunch after the demo.",
    "The printer on the second floor is out of paper.",
    "She played the cello at the concert.",
    "We should ship the update on Monday.",
    "The neural network learned the pattern quickly.",
    "Write a short note to thank the host.",
    "The train was delayed by twenty minutes.",
    "My laptop battery lasts about six hours.",
    "The landlord fixed the heater this week.",
    "Please lock the door when you leave.",
    "The parlor smelled like fresh bread.",
    "I bought a new pair of running shoes.",
    "The terminal window froze during the build.",
    "Our team won the trivia night again.",
    "The kitten chased a ball of yarn.",
    "He cooked pasta with garlic and lemon.",
    "Send the contract to the legal team.",
    "The museum opens at nine on weekends.",
    "Remember to water the plants on Sunday.",
    "The doctor said to rest for a few days.",
    "The budget for next quarter looks tight.",
    "I need to renew my passport soon.",
    "The garden is full of tomatoes this year.",
    "We watched a documentary about whales.",
    "The bridge was painted bright red.",
    "Please reply to the email by Thursday.",
    "The monarch butterfly migrates every fall.",
    "Nemo is a fish in a famous movie.",
    "The tram stops right in front of the hotel.",
    "Grab a coffee and join us in the lobby.",
    "The code compiles without any warnings now.",
    "Thank you for your patience and support.",
]

VOICES = ["Samantha", "Daniel", "Karen", "Moira", "Reed (English (US))"]


def terms_in(text):
    low = text.lower()
    return [t["canonical"] for t in TERMS if t["canonical"].lower() in low]


def clips():
    out = []
    for i, (text, say) in enumerate(WITH_TERMS):
        out.append({"id": f"t{i + 1:02}", "set": "terms", "text": text,
                    "say": say or text, "voice": VOICES[i % len(VOICES)],
                    "terms": terms_in(text)})
    for i, text in enumerate(TERM_FREE):
        assert not terms_in(text), text
        out.append({"id": f"f{i + 1:02}", "set": "term_free", "text": text,
                    "say": text, "voice": VOICES[(i + 2) % len(VOICES)], "terms": []})
    return out


def main():
    here = os.path.dirname(os.path.abspath(__file__))
    spec = {"terms": TERMS, "clips": clips()}
    if len(sys.argv) == 3 and sys.argv[1] == "--say":
        out = sys.argv[2]
        os.makedirs(out, exist_ok=True)
        for c in spec["clips"]:
            path = os.path.join(out, c["id"] + ".wav")
            subprocess.run(["say", "-v", c["voice"], "--file-format=WAVE",
                            "--data-format=LEI16@16000", "-o", path, c["say"]], check=True)
        return
    with open(os.path.join(here, "clips.json"), "w") as f:
        json.dump(spec, f, indent=1)
        f.write("\n")


if __name__ == "__main__":
    main()
