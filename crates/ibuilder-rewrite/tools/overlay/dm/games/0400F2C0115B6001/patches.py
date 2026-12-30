"""Tears of the Kingdom Switch 2 Edition: the ScreenPicker lifetime fix (Ultrahand / Recall crash) of 0100F2C0115B6000, without its frame-step rules
(upstream nxnative b16caec137). The rules and their stubs are those of that game's patch file."""
import importlib.util
import os

import nso_match

_path = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(nso_match.__file__))), 'games', '0100F2C0115B6000', 'patches.py')
_spec = importlib.util.spec_from_file_location('p_totk_screen_pick', _path)
_totk = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_totk)

MATCH_STUBS = {'main': _totk.MATCH_STUBS['main']}
