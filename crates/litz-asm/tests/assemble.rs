//! What the assembler promises: the bytes each form has on this chip, the
//! layout a program describes, and the errors it reports instead of guessing.

use litz_asm::{Chip, assemble};

fn bytes(source: &str) -> Vec<u8> {
    match assemble(Chip::Stc89c52, source) {
        Ok(image) => image.bytes,
        Err(errors) => panic!("{source:?} did not assemble: {errors:?}"),
    }
}

fn alone(source: &str) -> Vec<u8> {
    let full = format!("{source}\n");
    bytes(&full)
}

fn diagnostics(source: &str) -> Vec<(usize, String)> {
    match assemble(Chip::Stc89c52, source) {
        Ok(image) => panic!("{source:?} assembled to {:02X?}", image.bytes),
        Err(errors) => errors
            .into_iter()
            .map(|error| (error.line, error.message))
            .collect(),
    }
}

// ------------------------------------------------------------------ encodings

#[test]
fn each_data_transfer_form_encodes_as_the_table_says() {
    for (source, expected) in [
        ("MOV A, #0x12", vec![0x74, 0x12]),
        ("MOV A, #-1", vec![0x74, 0xFF]),
        ("MOV A, ACC", vec![0xE5, 0xE0]),
        ("MOV A, R7", vec![0xEF]),
        ("MOV A, @R1", vec![0xE7]),
        ("MOV R3, #5", vec![0x7B, 0x05]),
        ("MOV R0, A", vec![0xF8]),
        ("MOV R2, 0x30", vec![0xAA, 0x30]),
        ("MOV @R0, A", vec![0xF6]),
        ("MOV @R1, #0x7F", vec![0x77, 0x7F]),
        ("MOV @R0, P1", vec![0xA6, 0x90]),
        ("MOV 0x30, A", vec![0xF5, 0x30]),
        ("MOV P1, #0x0F", vec![0x75, 0x90, 0x0F]),
        // The source goes into the instruction before the destination.
        ("MOV 0x30, 0x40", vec![0x85, 0x40, 0x30]),
        ("MOV DPTR, #0x1234", vec![0x90, 0x12, 0x34]),
        ("MOV C, P1.0", vec![0xA2, 0x90]),
        ("MOV P1.0, C", vec![0x92, 0x90]),
        ("MOVX A, @DPTR", vec![0xE0]),
        ("MOVX @R1, A", vec![0xF3]),
        ("MOVX @DPTR, A", vec![0xF0]),
        ("MOVC A, @A+DPTR", vec![0x93]),
        ("MOVC A, @A + PC", vec![0x83]),
        ("PUSH PSW", vec![0xC0, 0xD0]),
        ("POP ACC", vec![0xD0, 0xE0]),
        ("XCH A, 0x30", vec![0xC5, 0x30]),
        ("XCH A, R1", vec![0xC9]),
        ("XCH A, @R0", vec![0xC6]),
        ("XCHD A, @R1", vec![0xD7]),
    ] {
        assert_eq!(alone(source), expected, "{source}");
    }
}

#[test]
fn each_arithmetic_form_encodes_as_the_table_says() {
    for (source, expected) in [
        ("ADD A, #1", vec![0x24, 0x01]),
        ("ADD A, 0x30", vec![0x25, 0x30]),
        ("ADD A, @R1", vec![0x27]),
        ("ADD A, R2", vec![0x2A]),
        ("ADDC A, #0x80", vec![0x34, 0x80]),
        ("SUBB A, R0", vec![0x98]),
        ("ORL A, #0x0F", vec![0x44, 0x0F]),
        ("ORL A, R0", vec![0x48]),
        ("ORL 0x30, A", vec![0x42, 0x30]),
        ("ORL 0x30, #0x0F", vec![0x43, 0x30, 0x0F]),
        ("ANL A, @R0", vec![0x56]),
        ("ANL 0x30, A", vec![0x52, 0x30]),
        ("ANL 0x30, #0xF0", vec![0x53, 0x30, 0xF0]),
        ("XRL A, #0xFF", vec![0x64, 0xFF]),
        ("XRL 0x30, A", vec![0x62, 0x30]),
        ("XRL 0x30, #0x0F", vec![0x63, 0x30, 0x0F]),
        ("INC A", vec![0x04]),
        ("INC 0x30", vec![0x05, 0x30]),
        ("INC @R1", vec![0x07]),
        ("INC R5", vec![0x0D]),
        ("INC DPTR", vec![0xA3]),
        ("DEC A", vec![0x14]),
        ("DEC 0x30", vec![0x15, 0x30]),
        ("DEC @R0", vec![0x16]),
        ("DEC R0", vec![0x18]),
        ("MUL AB", vec![0xA4]),
        ("DIV AB", vec![0x84]),
        ("DA A", vec![0xD4]),
        ("SWAP A", vec![0xC4]),
        ("RR A", vec![0x03]),
        ("RRC A", vec![0x13]),
        ("RL A", vec![0x23]),
        ("RLC A", vec![0x33]),
    ] {
        assert_eq!(alone(source), expected, "{source}");
    }
}

#[test]
fn each_bit_form_encodes_as_the_table_says() {
    for (source, expected) in [
        // P1 is at 0x90, so its bits address from 0x90; 0x20.3 is bit 3.
        ("SETB P1.0", vec![0xD2, 0x90]),
        ("SETB 0x20.3", vec![0xD2, 0x03]),
        ("SETB TR0", vec![0xD2, 0x8C]),
        ("SETB C", vec![0xD3]),
        ("CLR P1.7", vec![0xC2, 0x97]),
        ("CLR 0x2F.7", vec![0xC2, 0x7F]),
        ("CLR A", vec![0xE4]),
        ("CLR C", vec![0xC3]),
        ("CPL P3.2", vec![0xB2, 0xB2]),
        ("CPL C", vec![0xB3]),
        ("CPL A", vec![0xF4]),
        ("ANL C, P1.0", vec![0x82, 0x90]),
        ("ANL C, /P1.0", vec![0xB0, 0x90]),
        ("ORL C, 0x20.0", vec![0x72, 0x00]),
        ("ORL C, /0x20.1", vec![0xA0, 0x01]),
    ] {
        assert_eq!(alone(source), expected, "{source}");
    }
}

#[test]
fn each_control_transfer_form_encodes_as_the_table_says() {
    for (source, expected) in [
        ("NOP", vec![0x00]),
        ("AJMP 0x0100", vec![0x21, 0x00]),
        ("ACALL 0x0100", vec![0x31, 0x00]),
        ("AJMP 0x0000", vec![0x01, 0x00]),
        ("LJMP 0x1234", vec![0x02, 0x12, 0x34]),
        ("LCALL 0x1234", vec![0x12, 0x12, 0x34]),
        ("JMP @A+DPTR", vec![0x73]),
        ("RET", vec![0x22]),
        ("RETI", vec![0x32]),
        ("SJMP $", vec![0x80, 0xFE]),
        ("SJMP $+2", vec![0x80, 0x00]),
        ("SJMP $+4", vec![0x80, 0x02]),
        ("JC $", vec![0x40, 0xFE]),
        ("JNC $", vec![0x50, 0xFE]),
        ("JZ $", vec![0x60, 0xFE]),
        ("JNZ $", vec![0x70, 0xFE]),
        ("JB P1.0, $", vec![0x20, 0x90, 0xFD]),
        ("JNB P1.0, $", vec![0x30, 0x90, 0xFD]),
        ("JBC P1.0, $", vec![0x10, 0x90, 0xFD]),
        ("CJNE A, #1, $", vec![0xB4, 0x01, 0xFD]),
        ("CJNE A, 0x30, $", vec![0xB5, 0x30, 0xFD]),
        ("CJNE @R0, #1, $", vec![0xB6, 0x01, 0xFD]),
        ("CJNE @R1, #1, $", vec![0xB7, 0x01, 0xFD]),
        ("CJNE R7, #1, $", vec![0xBF, 0x01, 0xFD]),
        ("DJNZ R0, $", vec![0xD8, 0xFE]),
        ("DJNZ 0x30, $", vec![0xD5, 0x30, 0xFD]),
    ] {
        assert_eq!(alone(source), expected, "{source}");
    }
}

// --------------------------------------------------------------------- layout

#[test]
fn labels_resolve_backwards_and_forwards() {
    let image = assemble(
        Chip::Stc89c52,
        "\
            ; Count to zero, then loop where it started.
        start:
            MOV R0, #3
        again:
            DJNZ R0, again
            SJMP start
            LJMP afterwards
        afterwards:
            RET
        ",
    )
    .unwrap();
    assert_eq!(
        image.bytes,
        vec![
            0x78, 0x03, // MOV R0, #3
            0xD8, 0xFE, // DJNZ R0, again
            0x80, 0xFA, // SJMP start
            0x02, 0x00, 0x09, // LJMP afterwards
            0x22,
        ]
    );
    assert_eq!(
        image.symbols,
        vec![
            ("afterwards".to_string(), 9),
            ("again".to_string(), 2),
            ("start".to_string(), 0),
        ]
    );
}

#[test]
fn a_label_of_the_same_name_shadows_a_builtin_one() {
    // `P1` on its own is 0x90; a label of that name is the address it marks.
    let image = assemble(Chip::Stc89c52, "P1:\n MOV A, P1\n").unwrap();
    assert_eq!(image.bytes, vec![0xE5, 0x00]);
}

#[test]
fn equates_resolve_where_they_are_written() {
    let image = assemble(
        Chip::Stc89c52,
        "\
        COUNT EQU 3
        FLAG  = 0x20
        MOV R0, #COUNT
        SETB FLAG.0
        MOV R1, #COUNT * 2
        ",
    )
    .unwrap();
    assert_eq!(image.bytes, vec![0x78, 0x03, 0xD2, 0x00, 0x79, 0x06]);
    assert_eq!(
        image.symbols,
        vec![("COUNT".to_string(), 3), ("FLAG".to_string(), 0x20),]
    );
}

#[test]
fn org_moves_the_address_and_leaves_the_gap_erased() {
    let image = bytes(".org 0x0004\n.db 0xAA\n.org 0x0008\n.db 0xBB\n");
    assert_eq!(
        image,
        vec![0xFF, 0xFF, 0xFF, 0xFF, 0xAA, 0xFF, 0xFF, 0xFF, 0xBB]
    );
}

#[test]
fn dot_directives_carry_the_same_data_forms() {
    assert_eq!(
        bytes(".db 1, 2, 'A', '\\n', 0\n.dw 0x1234, 0xFFFF\n"),
        vec![0x01, 0x02, 0x41, 0x0A, 0x00, 0x12, 0x34, 0xFF, 0xFF]
    );
}

#[test]
fn ds_reserves_zeroed_bytes() {
    let image = bytes("DB 1\n.ds 3\nDB 2\n");
    assert_eq!(image, vec![0x01, 0x00, 0x00, 0x00, 0x02]);
}

#[test]
fn end_stops_the_program() {
    let image = bytes("DB 1\nEND\nDB 2\n");
    assert_eq!(image, vec![0x01]);
}

#[test]
fn db_also_assembles_the_opcodes_the_chip_does_not_have() {
    assert_eq!(alone("DB 0xA5"), vec![0xA5]);
}

// --------------------------------------------------------------------- errors

#[test]
fn a_name_that_is_nowhere_reports_its_line() {
    assert_eq!(
        diagnostics("NOP\nMOV A, #NOWHERE\n"),
        vec![(2, "\"NOWHERE\" is not defined".into())]
    );
}

#[test]
fn a_mnemonic_the_chip_does_not_have_is_refused() {
    assert_eq!(
        diagnostics("FROB A\n"),
        vec![(1, "FROB is not an instruction this chip has".into())]
    );
}

#[test]
fn a_relative_jump_past_its_reach_is_refused() {
    let errors = diagnostics(".org 0x0100\nSJMP far\n.org 0x0300\nfar: RET\n");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].0, 2);
    assert!(
        errors[0].1.contains("past the -128 to 127"),
        "{}",
        errors[0].1
    );
}

#[test]
fn ajmp_and_acall_stay_on_the_page_of_the_next_instruction() {
    let errors = diagnostics(".org 0x0800\nAJMP 0x0000\n");
    assert_eq!(
        errors,
        vec![(
            2,
            "0x0000 is on another 2 KiB page than the instruction after this one".into()
        )]
    );
}

#[test]
fn an_operand_too_wide_for_its_byte_is_refused() {
    assert_eq!(
        diagnostics("MOV A, #0x100\n"),
        vec![(1, "the immediate 256 does not fit in a byte".into())]
    );
}

#[test]
fn code_that_overlaps_what_is_already_there_is_refused() {
    let errors = diagnostics(".org 0x0100\n.db 1, 2\n.org 0x0101\n.db 3\n");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].1.contains("overlaps what 0x0101 already holds"),
        "{}",
        errors[0].1
    );
}

#[test]
fn a_program_past_the_end_of_the_code_is_refused() {
    let errors = diagnostics(".ds 0x2001\n");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].1.contains("does not fit in the code"),
        "{}",
        errors[0].1
    );

    let errors = diagnostics(".org 0x2001\n");
    assert_eq!(
        errors,
        vec![(1, "`.org` is past the end of the code".into())]
    );
}

#[test]
fn a_label_defined_twice_is_refused() {
    let errors = diagnostics("here: NOP\nhere: NOP\n");
    assert_eq!(errors, vec![(2, "\"here\" is defined twice".into())]);
}

#[test]
fn a_source_with_no_code_is_refused() {
    assert_eq!(
        diagnostics("; nothing but a comment\n"),
        vec![(0, "the source has no code in it".into())]
    );
}

// ------------------------------------------------------- against the decoder

/// The other direction of the same table: every opcode the chip can decode is
/// text the assembler must read back into the same bytes.
#[test]
fn every_opcode_survives_disassembling_and_reassembling() {
    // Operand bytes are 0x34 throughout: a plain direct address, an address
    // inside the bit-addressable RAM (0x20.4), and a relative offset of +52,
    // so one filler exercises every shape.
    let mut failures = Vec::new();
    for opcode in 0u8..=255 {
        let image = [opcode, 0x34, 0x34, 0x34, 0x00, 0x00, 0x00, 0x00];
        let (length, text) = litz_8051::disasm::decode(&image, 0);
        let source = format!("{text}\n");
        match assemble(Chip::Stc89c52, &source) {
            Ok(back) if back.bytes[..length] == image[..length] => {}
            Ok(back) => failures.push(format!(
                "{opcode:#04X} {text:?}: wrote {:02X?}, wanted {:02X?}",
                back.bytes,
                &image[..length]
            )),
            Err(errors) => failures.push(format!("{opcode:#04X} {text:?}: {errors:?}")),
        }
    }
    assert!(
        failures.is_empty(),
        "{} of 256 opcodes did not round-trip:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
