# Two-bank SoundFont test fixture

Program 0 is available in bank 0 (150 Hz, peak 1000) and bank 1 (600 Hz, peak 7000). Both are 640-frame loops of generated 48 kHz mono sine samples at MIDI key 60, followed by 46 guard samples. There are no recorded or downloaded sounds. The different levels let the renderer test distinguish banks without depending on phase or a machine-installed SoundFont.
