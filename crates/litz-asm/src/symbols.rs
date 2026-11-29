//! The names the part defines itself: the SFRs of the STC89C52 and the bits
//! they expose. A program can use `MOV A, P1` or `SETB TR0` without declaring
//! anything, and a label of the same name shadows the built-in one.

/// The value a built-in name stands for, if it is one.
///
/// SFR names resolve to their direct address, bit names to their bit address,
/// so both fit in an expression wherever a number would.
pub(crate) fn builtin(name: &str) -> Option<u32> {
    let name = name.to_ascii_uppercase();
    Some(match name.as_str() {
        // Special function registers.
        "P0" => 0x80,
        "SP" => 0x81,
        "DPL" => 0x82,
        "DPH" => 0x83,
        "DPL1" => 0x84,
        "DPH1" => 0x85,
        "PCON" => 0x87,
        "TCON" => 0x88,
        "TMOD" => 0x89,
        "TL0" => 0x8A,
        "TL1" => 0x8B,
        "TH0" => 0x8C,
        "TH1" => 0x8D,
        "AUXR" => 0x8E,
        "P1" => 0x90,
        "SCON" => 0x98,
        "SBUF" => 0x99,
        "P2" => 0xA0,
        "AUXR1" => 0xA2,
        "IE" => 0xA8,
        "P3" => 0xB0,
        "IPH" => 0xB7,
        "IP" => 0xB8,
        "XICON" => 0xC0,
        "WDT_CONTR" => 0xC1,
        "T2CON" => 0xC8,
        "T2MOD" => 0xC9,
        "RCAP2L" => 0xCA,
        "RCAP2H" => 0xCB,
        "TL2" => 0xCC,
        "TH2" => 0xCD,
        "PSW" => 0xD0,
        "ACC" => 0xE0,
        "P4" => 0xE8,
        "B" => 0xF0,
        // TCON.
        "IT0" => 0x88,
        "IE0" => 0x89,
        "IT1" => 0x8A,
        "IE1" => 0x8B,
        "TR0" => 0x8C,
        "TF0" => 0x8D,
        "TR1" => 0x8E,
        "TF1" => 0x8F,
        // SCON.
        "RI" => 0x98,
        "TI" => 0x99,
        "RB8" => 0x9A,
        "TB8" => 0x9B,
        "REN" => 0x9C,
        "SM2" => 0x9D,
        "SM1" => 0x9E,
        "SM0" => 0x9F,
        // IE.
        "EX0" => 0xA8,
        "ET0" => 0xA9,
        "EX1" => 0xAA,
        "ET1" => 0xAB,
        "ES" => 0xAC,
        "EA" => 0xAF,
        // IP.
        "PX0" => 0xB8,
        "PT0" => 0xB9,
        "PX1" => 0xBA,
        "PT1" => 0xBB,
        "PS" => 0xBC,
        // T2CON.
        "CP_RL2" => 0xC8,
        "C_T2" => 0xC9,
        "TR2" => 0xCA,
        "EXEN2" => 0xCB,
        "TCLK" => 0xCC,
        "RCLK" => 0xCD,
        "EXF2" => 0xCE,
        "TF2" => 0xCF,
        // PSW. `P` is the parity bit, not P0's high bit.
        "P" => 0xD0,
        "OV" => 0xD2,
        "RS0" => 0xD3,
        "RS1" => 0xD4,
        "F0" => 0xD5,
        "AC" => 0xD6,
        "CY" => 0xD7,
        _ => return None,
    })
}

/// The bit address a `name.bit` operand stands for.
///
/// A byte in the bit-addressable RAM block (0x20 to 0x2F) and an eight-aligned
/// SFR both address their bits from the byte address; anything else is not
/// bit-addressable.
pub(crate) fn bit_of(byte: i64, bit: u8) -> Result<u8, String> {
    let byte = u8::try_from(byte).map_err(|_| format!("{byte:#x} is not an address"))?;
    let value = if (0x20..=0x2F).contains(&byte) {
        (byte - 0x20) * 8 + bit
    } else if byte >= 0x80 && byte % 8 == 0 {
        byte + bit
    } else {
        return Err(format!(
            "{byte:#04x}.{bit} is not bit addressable; only 0x20 to 0x2f and the SFRs at 0x80 and up are"
        ));
    };
    Ok(value)
}
