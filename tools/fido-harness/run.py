#!/usr/bin/env python3
"""python-fido2 against the security key, verified by fido2.server.Fido2Server.

    tools/fido-harness/run.py --target emulator [--scenario NAME ...]
    tools/fido-harness/run.py --target hid --approver devctl [--scenario NAME ...]

`hid` is the real board over USB with a fido-test-approve build (see
board_scenarios.py for what differs there).

Creates tools/fido-harness/.venv on first use. This file only does that and the
command line, so it must stay valid for an old system python3.
"""

import argparse
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
VENV = os.path.join(HERE, ".venv")
PYTHON = os.environ.get("FIDO_HARNESS_PYTHON", "/opt/homebrew/bin/python3.13")


def enter_venv():
    """Re-executes under the venv, creating or updating it first."""
    requirements = os.path.join(HERE, "requirements.txt")
    stamp = os.path.join(VENV, "requirements.installed")
    python = os.path.join(VENV, "bin", "python")
    with open(requirements) as f:
        wanted = f.read()
    installed = None
    if os.path.exists(stamp):
        with open(stamp) as f:
            installed = f.read()
    if installed != wanted:
        if not os.path.exists(python):
            subprocess.check_call([PYTHON, "-m", "venv", VENV])
        subprocess.check_call([python, "-m", "pip", "install", "-q", "-r", requirements])
        with open(stamp, "w") as f:
            f.write(wanted)
    if os.path.realpath(sys.prefix) != os.path.realpath(VENV):
        os.execv(python, [python] + sys.argv)


def main():
    enter_venv()
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--target", choices=["emulator", "hid"], default="emulator")
    parser.add_argument("--approver", choices=["devctl"], help="who answers the prompts (hid)")
    parser.add_argument("--devctl", help="devctl binary (default: built with cargo)")
    parser.add_argument("--scenario", action="append", help="run only this one (repeatable)")
    parser.add_argument("--list", action="store_true", help="list the scenarios")
    parser.add_argument("--list-hid", action="store_true", help="list real FIDO HID devices")
    args = parser.parse_args()

    if args.list_hid:
        from fido2.ctap2 import Ctap2
        from fido2.hid import CtapHidDevice

        for device in CtapHidDevice.list_devices():
            d = device.descriptor
            print(f"{d.vid:04x}:{d.pid:04x} {d.product_name} {d.path}")
            info = Ctap2(device).get_info()
            print(f"  getInfo: versions={info.versions} options={info.options}")
        return 0

    if args.target == "hid":
        if args.approver != "devctl":
            parser.error("--target hid needs --approver devctl")
        import board_scenarios

        if args.list:
            for name, _ in board_scenarios.SCENARIOS:
                print(name)
            return 0
        return board_scenarios.run(args.scenario, args.devctl)

    import scenarios

    if args.list:
        for name, _ in scenarios.SCENARIOS:
            print(name)
        return 0
    return scenarios.run(args.scenario)


if __name__ == "__main__":
    sys.path.insert(0, HERE)
    sys.exit(main())
