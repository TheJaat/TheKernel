#!/usr/bin/env python3
"""dtb-thermal.py IN OUT [--scmi] - copies a device tree blob, adding a thermal
zone as a board's tree has one (m7-power-1, K243 on ARM).

QEMU's virt machine has no thermal zones; a board's tree (a Raspberry
Pi 4's, say) describes its sensor and its zones as the devicetree
binding `thermal-zones` says. Added at the end of the root:

  thermal-sensor  compatible "taaj,fake-thermal", phandle 0x7001,
                    #thermal-sensor-cells 1 (no device behind it)
  fan               phandle 0x7004, #cooling-cells 2
  thermal-zones/cpu-thermal
                    polling-delay 1000, polling-delay-passive 250,
                    thermal-sensors <0x7001 0>;
                    trips: cpu-alert 80000 (passive, phandle 0x7002),
                    cpu-crit 90000 (critical, phandle 0x7003);
                    cooling-maps/map0: trip cpu-alert, the fan.

With --scmi (k243-sensors-1), an SCMI platform as an ARM board's tree
has one, and a zone read through it:

  scmi-shmem@5ff00000  compatible "arm,scmi-shmem", reg 0x5ff00000, 4 KiB,
                    phandle 0x7010 (the test reserves the top MiB, so it
                    is no memory the kernel hands out)
  scmi              compatible "arm,scmi-smc", arm,smc-id 0x82000010,
                    shmem <0x7010>; protocol@15 (the sensors), phandle
                    0x7011, #thermal-sensor-cells 1
  thermal-zones/soc-thermal
                    polling-delay 2000, thermal-sensors <0x7011 0>;
                    trips: soc-crit 95000 (critical, phandle 0x7012).

QEMU has no SCMI platform. The function id is a SiP's fast call, as a
board's firmware gives its SCMI channel (the kernel refuses a PSCI or
architecture id, which would do something else). QEMU answers every
call on its PSCI conduit, and one it does not know with SMCCC's
NOT_SUPPORTED (-1): the kernel must take that as no SCMI at once, say
so and leave.

QEMU's own phandles start at 0x8000, so these do not meet them. The
strings block is assumed to follow the structure block, as QEMU's
dumpdtb and dtc lay them out.
"""
import struct
import sys

BEGIN, END, PROP, NOP, FINISH = 1, 2, 3, 4, 9


def main():
    source, target = sys.argv[1:3]
    scmi = "--scmi" in sys.argv[3:]
    blob = bytearray(open(source, "rb").read())
    (magic, total, structure, strings, reserved, version, last, boot_cpu, strings_size, structure_size) = struct.unpack(">10I", blob[:40])
    assert magic == 0xD00DFEED, "not a device tree"
    if strings != structure + structure_size:
        sys.exit("dtb-thermal: the strings block does not follow the structure block")
    new_strings = bytearray(blob[strings:strings + strings_size])

    def name_offset(name):
        key = name.encode() + b"\0"
        at = new_strings.find(key)
        # A match must start a string: at 0 or after a NUL.
        while at > 0 and new_strings[at - 1] != 0:
            at = new_strings.find(key, at + 1)
        if at < 0:
            at = len(new_strings)
            new_strings.extend(key)
        return at

    out = bytearray()

    def pad():
        while len(out) % 4:
            out.append(0)

    def begin(name):
        out.extend(struct.pack(">I", BEGIN) + name.encode() + b"\0")
        pad()

    def end():
        out.extend(struct.pack(">I", END))

    def prop(name, value):
        out.extend(struct.pack(">III", PROP, len(value), name_offset(name)) + value)
        pad()

    def cells(name, *values):
        prop(name, b"".join(struct.pack(">I", v & 0xFFFFFFFF) for v in values))

    def text(name, value):
        prop(name, value.encode() + b"\0")

    begin("thermal-sensor")
    text("compatible", "taaj,fake-thermal")
    cells("#thermal-sensor-cells", 1)
    cells("phandle", 0x7001)
    end()
    begin("fan")
    cells("#cooling-cells", 2)
    cells("phandle", 0x7004)
    end()
    if scmi:
        begin("scmi-shmem@5ff00000")
        text("compatible", "arm,scmi-shmem")
        cells("reg", 0, 0x5FF00000, 0, 0x1000)
        cells("phandle", 0x7010)
        end()
        begin("scmi")
        text("compatible", "arm,scmi-smc")
        cells("arm,smc-id", 0x82000010)
        cells("shmem", 0x7010)
        cells("#address-cells", 1)
        cells("#size-cells", 0)
        begin("protocol@15")
        cells("reg", 0x15)
        cells("#thermal-sensor-cells", 1)
        cells("phandle", 0x7011)
        end()
        end()
    begin("thermal-zones")
    begin("cpu-thermal")
    cells("polling-delay", 1000)
    cells("polling-delay-passive", 250)
    cells("thermal-sensors", 0x7001, 0)
    begin("trips")
    for name, temperature, kind, phandle in (("cpu-alert", 80000, "passive", 0x7002), ("cpu-crit", 90000, "critical", 0x7003)):
        begin(name)
        cells("temperature", temperature)
        cells("hysteresis", 2000)
        text("type", kind)
        cells("phandle", phandle)
        end()
    end()
    begin("cooling-maps")
    begin("map0")
    cells("trip", 0x7002)
    cells("cooling-device", 0x7004, -1, -1)
    end()
    end()
    end()
    if scmi:
        begin("soc-thermal")
        cells("polling-delay", 2000)
        cells("thermal-sensors", 0x7011, 0)
        begin("trips")
        begin("soc-crit")
        cells("temperature", 95000)
        cells("hysteresis", 2000)
        text("type", "critical")
        cells("phandle", 0x7012)
        end()
        end()
        end()
    end()

    # The root's END is the last END before FINISH.
    struct_block = blob[structure:structure + structure_size]
    finish_at = len(struct_block) - 4
    assert struct.unpack(">I", struct_block[finish_at:])[0] == FINISH, "the structure block does not end with FINISH"
    root_end = finish_at - 4
    assert struct.unpack(">I", struct_block[root_end:finish_at])[0] == END, "the root's END is not last"
    new_struct = struct_block[:root_end] + out + struct_block[root_end:]
    head = blob[:structure]
    body = new_struct + new_strings
    new_total = len(head) + len(body)
    header = struct.pack(">10I", magic, new_total, structure, structure + len(new_struct), reserved, version, last, boot_cpu, len(new_strings), len(new_struct))
    open(target, "wb").write(header + head[40:] + body)


main()
