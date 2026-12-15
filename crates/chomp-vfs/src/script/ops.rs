//! The instructions of compiled scripts: their names and operands, read off
//! the game's interpreter (one entry per handler), and the listing of a
//! script's code. The names are Chomp's own; a handler whose work is not
//! known is listed by its number.
//!
//! A function starts with `enter`, which says how many arguments it takes
//! and how many locals it keeps. Everything works on a stack of 64-bit
//! slots. A jump is relative to where its operand is stored.

use std::collections::{BTreeSet, HashSet};
use std::fmt::Write;

use super::{operand, u32_le, handler, Script};

/// Name and operands of each handler. Operands, a letter each:
/// b w x f  u8, u16, u32, f32
/// s        i8
/// V K      a u32 and a u64 that may be a name's hash
/// T        a type, numbered across the modules
/// m        which module (u8)
/// 4 2      a place in that module's code (u32, u16)
/// E        arguments and locals, half a byte each
/// A L      arguments (u8), locals (u16)
/// a        what the locals are aligned to, as a power of two
/// t g      a type in a u16, an engine type (u8)
/// y Y      which of a type's methods (u8, u16)
/// e        an engine type and which of its methods
/// N        a native's handler, its arguments and what it returns
/// j i      a jump (i32, i8)
/// S        how many cases, and where their jumps are in the data
const OPS: [(&str, &str); 530] = [
    ("nop", ""), ("arg", "b"), ("arg 0", ""), ("arg 1", ""), ("arg 2", ""), ("arg 3", ""), // 0
    ("arg 4", ""), ("args", "bb"), ("args", "bb"), ("set_arg", "b"), ("set_args", "bb"), ("arg_ref", "b"), // 6
    ("local", "b"), ("local 0", ""), ("local 1", ""), ("local 2", ""), ("local 3", ""), ("local 4", ""), // 12
    ("local 5", ""), ("local 6", ""), ("locals", "bb"), ("locals", "bb"), ("local_ref", "b"), ("set_local", "b"), // 18
    ("set_local 0", ""), ("set_local 1", ""), ("set_local 2", ""), ("set_local 3", ""), ("set_local 4", ""), ("set_local 5", ""), // 24
    ("set_local 6", ""), ("set_locals", "bb"), ("keep_local", "b"), ("int 0", ""), ("int 1", ""), ("int 2", ""), // 30
    ("int 3", ""), ("int 4", ""), ("int 5", ""), ("int 6", ""), ("int 7", ""), ("int 8", ""), // 36
    ("int 9", ""), ("int -1", ""), ("float 1.0", ""), ("int", "b"), ("int", "V"), ("type", "T"), // 42
    ("key", "K"), ("bytes", "bbbb"), ("vec4", "ffff"), ("bit", "b"), ("data_ref", "x"), ("dup", ""), // 48
    ("dup_slots", "b"), ("pick", "s"), ("field_i8", "b"), ("field_u8", "b"), ("field_i16", "b"), ("field_u16", "b"), // 54
    ("field_i32", "b"), ("self_i32", "b"), ("field_i64", "b"), ("self_i64", "b"), ("field_n", "bb"), ("field_ref", "b"), // 60
    ("inner_i8", "b"), ("inner_u8", "b"), ("inner_i16", "b"), ("inner_u16", "b"), ("inner_i32", "b"), ("inner_i64", "b"), // 66
    ("inner_n", "bb"), ("slots_i8", "bb"), ("slots_u8", "bb"), ("slots_i16", "bb"), ("slots_u16", "bb"), ("slots_i32", "bb"), // 72
    ("slots_i64", "bb"), ("slots_n", "bbb"), ("load_at_i8", "b"), ("load_at_u8", "b"), ("load_at_i16", "b"), ("load_at_u16", "b"), // 78
    ("load_at_i32", "b"), ("self_at_i32", "b"), ("load_at_i64", "b"), ("self_at_i64", "b"), ("load_at_n", "bb"), ("add_offset", "b"), // 84
    ("static_i8", "mb"), ("static_u8", "mb"), ("static_i16", "mb"), ("static_u16", "mb"), ("static_i32", "mb"), ("static_i64", "mb"), // 90
    ("static_n", "mbb"), ("static_ref", "mb"), ("", "b"), ("set_field_8", "b"), ("set_field_16", "b"), ("set_field_32", "b"), // 96
    ("set_field_64", "b"), ("set_field_ref", "b"), ("set_field_n", "bb"), ("set_field_slots", "bb"), ("set_field_n_ref", "bb"), ("set_inner_8", "b"), // 102
    ("set_inner_16", "b"), ("set_inner_32", "b"), ("set_inner_64", "b"), ("set_inner_ref", "b"), ("set_inner_n", "bb"), ("store_at_8", "b"), // 108
    ("store_at_16", "b"), ("store_at_32", "b"), ("store_at_64", "b"), ("store_at_ref", "b"), ("store_at_n", "bb"), ("store_at_slots", "bb"), // 114
    ("store_at_n_ref", "bb"), ("set_static_8", "mb"), ("set_static_16", "mb"), ("set_static_32", "mb"), ("set_static_64", "mb"), ("set_static_n", "mbb"), // 120
    ("function", "m4"), ("method", "Ty"), ("pop", ""), ("pop", "b"), ("sink", "b"), ("enter", "E"), // 126
    ("enter", "Ea"), ("call", "m4"), ("call", "m2"), ("call_virtual", "ATy"), ("call_virtual", "Aty"), ("call_virtual", "Agy"), // 132
    ("call_engine", "e"), ("native", "N"), ("call_delegate", "ww"), ("cast", "Tb"), ("cast_engine", "bb"), ("skip_header", "b"), // 138
    ("return", ""), ("return 1", ""), ("return", "b"), ("new_engine_array", "b"), ("set_elem_ref", ""), ("box_engine", "b"), // 144
    ("box", "T"), ("new", "Tb"), ("", ""), ("type_object", "T"), ("elem_i64", ""), ("elem_ref", ""), // 150
    ("jump", "j"), ("jump", "i"), ("switch", "S"), ("jump_if_not", "j"), ("jump_if_not", "i"), ("jump_if_not_i64", "j"), // 156
    ("jump_if", "j"), ("jump_if", "i"), ("jump_if_i64", "j"), ("jump_if_eq_i32", "j"), ("jump_if_eq_i64", "j"), ("jump_if_eq_f32", "j"), // 162
    ("jump_if_eq_f64", "j"), ("jump_if_ne_i32", "j"), ("jump_if_ne_i64", "j"), ("jump_if_ne_f32", "j"), ("jump_if_ne_f64", "j"), ("jump_if_gt_i32", "j"), // 168
    ("jump_if_gt_u32", "j"), ("jump_if_gt_i64", "j"), ("jump_if_gt_u64", "j"), ("jump_if_gt_f32", "j"), ("jump_if_gt_f64", "j"), ("jump_if_ge_i32", "j"), // 174
    ("jump_if_ge_u32", "j"), ("jump_if_ge_i64", "j"), ("jump_if_ge_u64", "j"), ("jump_if_ge_f32", "j"), ("jump_if_ge_f64", "j"), ("jump_if_lt_i32", "j"), // 180
    ("jump_if_lt_u32", "j"), ("jump_if_lt_i64", "j"), ("jump_if_lt_u64", "j"), ("jump_if_lt_f32", "j"), ("jump_if_lt_f64", "j"), ("jump_if_le_i32", "j"), // 186
    ("jump_if_le_u32", "j"), ("jump_if_le_i64", "j"), ("jump_if_le_u64", "j"), ("jump_if_le_f32", "j"), ("jump_if_le_f64", "j"), ("not_i32", ""), // 192
    ("not_i64", ""), ("bool_i32", ""), ("bool_i64", ""), ("eq_i32", ""), ("eq_i64", ""), ("eq_f32", ""), // 198
    ("eq_f64", ""), ("gt_i32", ""), ("gt_u32", ""), ("gt_i64", ""), ("gt_u64", ""), ("gt_f32", ""), // 204
    ("gt_f64", ""), ("lt_i32", ""), ("lt_u32", ""), ("lt_i64", ""), ("lt_u64", ""), ("lt_f32", ""), // 210
    ("lt_f64", ""), ("ne_i32", ""), ("ne_i64", ""), ("ne_f32", ""), ("ne_f64", ""), ("ge_i32", ""), // 216
    ("ge_u32", ""), ("ge_i64", ""), ("ge_u64", ""), ("ge_f32", ""), ("ge_f64", ""), ("le_i32", ""), // 222
    ("le_u32", ""), ("le_i64", ""), ("le_u64", ""), ("le_f32", ""), ("le_f64", ""), ("select", ""), // 228
    ("choose", "bb"), ("choose", "VV"), ("choose", "KK"), ("load_i8", ""), ("load_u8", ""), ("load_i16", ""), // 234
    ("load_u16", ""), ("load_i32", ""), ("load_i64", ""), ("load_n", "w"), ("store_8", ""), ("store_16", ""), // 240
    ("store_32", ""), ("store_64", ""), ("store_ref", ""), ("load_under", "b"), ("add_i32", ""), ("add_i64", ""), // 246
    ("add_f32", ""), ("add_f64", ""), ("sub_i32", ""), ("sub_i64", ""), ("sub_f32", ""), ("sub_f64", ""), // 252
    ("inc", ""), ("inc_arg", "b"), ("inc_local", "b"), ("inc_field", "b"), ("inc_at", "b"), ("arg_then_inc", "b"), // 258
    ("local_then_inc", "b"), ("dec", ""), ("dec_arg", "b"), ("dec_local", "b"), ("dec_field", "b"), ("dec_at", "b"), // 264
    ("arg_then_dec", "b"), ("local_then_dec", "b"), ("mul_i32", ""), ("mul_i64", ""), ("mul_f32", ""), ("mul_f64", ""), // 270
    ("div_i32", ""), ("div_u32", ""), ("div_i64", ""), ("div_u64", ""), ("div_f32", ""), ("div_f64", ""), // 276
    ("mod_i32", ""), ("mod_u32", ""), ("mod_i64", ""), ("mod_u64", ""), ("mod_f32", ""), ("mod_f64", ""), // 282
    ("and_i32", ""), ("and_i64", ""), ("or_i32", ""), ("or_i64", ""), ("xor_i32", ""), ("xor_i64", ""), // 288
    ("bitnot_i32", ""), ("bitnot_i64", ""), ("shl_i32", ""), ("shl_i64", ""), ("shr_i32", ""), ("shr_u32", ""), // 294
    ("shr_i64", ""), ("shr_u64", ""), ("neg_i32", ""), ("neg_i64", ""), ("neg_f32", ""), ("neg_f64", ""), // 300
    ("abs_i32", ""), ("abs_i64", ""), ("abs_f32", ""), ("sqrt", ""), ("square", ""), ("pow_i32", ""), // 306
    ("pow_i64", ""), ("pow_f32", ""), ("", ""), ("", ""), ("", ""), ("", ""), // 312
    ("", ""), ("", ""), ("", ""), ("max_i32", ""), ("max_u32", ""), ("max_i64", ""), // 318
    ("max_u64", ""), ("max_f32", ""), ("min_i32", ""), ("min_u32", ""), ("min_i64", ""), ("min_u64", ""), // 324
    ("min_f32", ""), ("round", ""), ("floor", ""), ("ceil", ""), ("clamp_i32", ""), ("clamp_u32", ""), // 330
    ("clamp_f32", ""), ("lerp", ""), ("sign_i32", ""), ("sign_i64", ""), ("sign_f32", ""), ("to_i8", ""), // 336
    ("to_i8", ""), ("to_u8", ""), ("to_u8", ""), ("to_i16", ""), ("to_i16", ""), ("to_u16", ""), // 342
    ("to_u16", ""), ("nop", ""), ("f32_to_i32", ""), ("f64_to_i32", ""), ("nop", ""), ("i32_to_i64", ""), // 348
    ("f32_to_i64", ""), ("f64_to_i64", ""), ("u32_to_u64", ""), ("i32_to_f32", ""), ("u32_to_f32", ""), ("i64_to_f32", ""), // 354
    ("u64_to_f32", ""), ("f64_to_f32", ""), ("i32_to_f64", ""), ("u32_to_f64", ""), ("i64_to_f64", ""), ("u64_to_f64", ""), // 360
    ("f32_to_f64", ""), ("new_engine_struct", "e"), ("new_struct", "bb"), ("new_engine_struct", "e"), ("unbox_engine", "b"), ("unbox", "T"), // 366
    ("skip_header", ""), ("box_engine", "bb"), ("box", "Tb"), ("", "x"), ("", "b"), ("zero", "w"), // 372
    ("equal_n", "w"), ("new_array", "T"), ("array_data", ""), ("array_len", ""), ("elem_i8", ""), ("elem_u8", ""), // 378
    ("elem_i16", ""), ("elem_u16", ""), ("elem_i32", ""), ("elem_n", ""), ("set_elem_8", ""), ("set_elem_16", ""), // 384
    ("set_elem_32", ""), ("set_elem_64", ""), ("set_elem_n", "b"), ("local", "w"), ("locals", "ww"), ("local_ref", "w"), // 390
    ("set_local", "w"), ("set_locals", "ww"), ("enter", "ALa"), ("call_virtual", "ATY"), ("method", "TY"), ("", "w"), // 396
    ("new_struct", "wb"), ("field_i8", "w"), ("field_u8", "w"), ("field_i16", "w"), ("field_u16", "w"), ("field_i32", "w"), // 402
    ("field_i64", "w"), ("field_n", "ww"), ("field_ref", "w"), ("slots_i8", "ww"), ("slots_u8", "ww"), ("slots_i16", "ww"), // 408
    ("slots_u16", "ww"), ("slots_i32", "ww"), ("slots_i64", "ww"), ("slots_n", "www"), ("load_at_i8", "w"), ("load_at_u8", "w"), // 414
    ("load_at_i16", "w"), ("load_at_u16", "w"), ("load_at_i32", "w"), ("load_at_i64", "w"), ("load_at_n", "ww"), ("add_offset", "w"), // 420
    ("static_i8", "mx"), ("static_u8", "mx"), ("static_i16", "mx"), ("static_u16", "mx"), ("static_i32", "mx"), ("static_i64", "mx"), // 426
    ("static_n", "mxw"), ("static_ref", "mx"), ("set_field_8", "w"), ("set_field_16", "w"), ("set_field_32", "w"), ("set_field_64", "w"), // 432
    ("set_field_ref", "w"), ("set_field_n", "ww"), ("store_at_8", "w"), ("store_at_16", "w"), ("store_at_32", "w"), ("store_at_64", "w"), // 438
    ("store_at_ref", "w"), ("store_at_n", "ww"), ("set_static_8", "mx"), ("set_static_16", "mx"), ("set_static_32", "mx"), ("set_static_64", "mx"), // 444
    ("set_static_n", "mxw"), ("shared_i8", "mx"), ("shared_u8", "mx"), ("shared_i16", "mx"), ("shared_u16", "mx"), ("shared_i32", "mx"), // 450
    ("shared_i64", "mx"), ("shared_n", "mxw"), ("shared_ref", "mx"), ("", "xwb"), ("array_len_i64", ""), ("", "x"), // 456
    ("", "x"), ("", "x"), ("", "x"), ("", "w"), ("", "w"), ("", ""), // 462
    ("", "b"), ("", ""), ("", "b"), ("", "b"), ("slot_ref", "b"), ("vec_add", ""), // 468
    ("vec_sub", ""), ("vec_mul", ""), ("vec_div", ""), ("vec_min", ""), ("vec_max", ""), ("vec_clamp", ""), // 474
    ("vec_lerp", ""), ("vec_scale", ""), ("vec_mul_add", ""), ("vec_dot4", ""), ("vec_normalize4", ""), ("vec_splat", ""), // 480
    ("vec_dot3", ""), ("vec_normalize3", ""), ("vec_make", ""), ("vec3", "fff"), ("arg_vec", "b"), ("set_arg_vec", "b"), // 486
    ("local_vec", "b"), ("set_local_vec", "b"), ("keep_local_vec", "b"), ("field_vec", "b"), ("set_field_vec", "b"), ("inner_vec", "b"), // 492
    ("set_inner_vec", "b"), ("load_at_vec", "b"), ("store_at_vec", "b"), ("static_vec", "mx"), ("set_static_vec", "mx"), ("slots_vec", "bb"), // 498
    ("shared_vec", "mx"), ("", "xxxx"), ("", ""), ("", "xb"), ("", "xb"), ("", "xw"), // 504
    ("", "xw"), ("", "w"), ("", "w"), ("", "w"), ("", "w"), ("", ""), // 510
    ("", "x"), ("", "xw"), ("", "xb"), ("", "xb"), ("", "x"), ("", ""), // 516
    ("", "x"), ("", "x"), ("", ""), ("", ""), ("", ""), ("", "x"), // 522
    ("", "x"), ("", "xb"), // 528
];

/// Cases of a switch listed on its line.
const CASES: usize = 64;

/// One instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Instruction {
    /// Where in the code.
    pub at: u32,
    /// The interpreter's handler.
    pub op: u16,
}

impl Instruction {
    pub fn name(self) -> &'static str {
        OPS[self.op as usize].0
    }

    fn kinds(self) -> &'static str {
        OPS[self.op as usize].1
    }

    /// Bytes it takes, operands included.
    pub fn len(self) -> usize {
        2 + self.kinds().bytes().map(size).sum::<usize>()
    }

    /// Where its operands are stored.
    fn operands(self) -> usize {
        self.at as usize + 2
    }

    fn starts_function(self) -> bool {
        self.name() == "enter"
    }
}

fn size(kind: u8) -> usize {
    match kind {
        b'w' | b'2' | b'e' | b'L' | b't' | b'Y' => 2,
        b'x' | b'f' | b'V' | b'T' | b'4' | b'j' => 4,
        b'N' => 6,
        b'K' | b'S' => 8,
        _ => 1,
    }
}

/// What a listing calls things.
pub struct Names<'a> {
    /// The hash of the native whose handler is there.
    pub native: &'a dyn Fn(u32) -> Option<u64>,
    /// The name a u32 hash stands for.
    pub hash: &'a dyn Fn(u32) -> Option<String>,
    /// The name a 64-bit key stands for.
    pub key: &'a dyn Fn(u64) -> Option<String>,
}

impl<'a> Script<'a> {
    /// The instructions in order, up to the first that is not one.
    pub fn instructions(&self) -> impl Iterator<Item = Instruction> + use<'a> {
        let code = self.code;
        let mut at = 0;
        std::iter::from_fn(move || {
            if at + 2 > code.len() {
                return None;
            }
            let op = handler(code, at);
            let i = (usize::from(op) < OPS.len()).then_some(Instruction { at: at as u32, op })?;
            (at + i.len() <= code.len()).then(|| at += i.len())?;
            Some(i)
        })
    }

    /// Whether all of the code reads as instructions. When not, the script
    /// is for another interpreter and what is read of it means nothing.
    pub fn is_readable(&self) -> bool {
        self.instructions().last().is_some_and(|i| i.at as usize + i.len() == self.code.len())
    }

    /// Where the functions start: what opens a frame, and what this
    /// script's own code calls.
    pub fn functions(&self) -> BTreeSet<u32> {
        self.instructions().filter_map(|i| {
            if i.starts_function() {
                return Some(i.at);
            }
            let wide = match i.kinds() { "m4" => 4, "m2" => 2, _ => return None };
            let o = operand(self.code, i.operands(), 1 + wide)?;
            (o[0] == 0).then(|| whole(&o[1..]) as u32)
        }).collect()
    }

    /// The u32 and u64 values the code pushes, names' hashes among them.
    pub fn constants(&self) -> (HashSet<u32>, HashSet<u64>) {
        let mut out = (HashSet::new(), HashSet::new());
        for i in self.instructions() {
            let mut k = 0;
            let o = || operand(self.code, i.operands(), i.len() - 2).unwrap_or_default();
            for kind in i.kinds().bytes() {
                match kind {
                    b'V' => { out.0.insert(whole(&o()[k..k + 4]) as u32); }
                    b'K' => { out.1.insert(whole(&o()[k..k + 8])); }
                    _ => {}
                }
                k += size(kind);
            }
        }
        out
    }

    /// The instruction as a line of text: its name, then its operands.
    pub fn text(&self, i: Instruction, names: &Names) -> String {
        let mut out = if i.name().is_empty() { format!("op_{}", i.op) } else { i.name().to_string() };
        let Some(o) = operand(self.code, i.operands(), i.len() - 2) else { return out };
        let mut k = 0;
        let mut module = None;
        let mut note = None;
        for kind in i.kinds().bytes() {
            let b = &o[k..k + size(kind)];
            let v = whole(b);
            let _ = match kind {
                b's' => write!(out, " {}", b[0] as i8),
                b'f' => write!(out, " {}", f32::from_bits(v as u32)),
                b'V' => {
                    let v = v as u32;
                    let near = (v as i32).unsigned_abs() < 0x1_0000;
                    note = note.or_else(|| if near { None } else { (names.hash)(v).or_else(|| as_float(v)) });
                    if near { write!(out, " {}", v as i32) } else { write!(out, " {v:#010x}") }
                }
                b'K' => {
                    note = note.or_else(|| (names.key)(v));
                    write!(out, " {v:#018x}")
                }
                b'A' => write!(out, " {v} args{}", if i.starts_function() { "," } else { "" }),
                b'L' => write!(out, " {v} locals"),
                b'a' => if v > 0 { write!(out, ", aligned to {}", 1u64 << v.min(63)) } else { Ok(()) },
                b'g' => write!(out, " engine#{v}"),
                b'y' | b'Y' => write!(out, ".{v}"),
                b'T' | b't' => write!(out, " {}", self.type_text(v as u32, names)),
                b'm' => {
                    module = Some(v as usize);
                    Ok(())
                }
                // The numbers after a module are places in it.
                b'4' | b'2' => {
                    let from = self.module_text(module.unwrap_or(0), names);
                    write!(out, " {from}{v:x}")
                }
                b'E' => write!(out, " {} args, {} locals", v >> 4, v & 15),
                b'e' => write!(out, " {}.{}", v >> 8, v & 255),
                b'N' => {
                    let target = whole(&b[..4]) as u32;
                    match (names.native)(target) {
                        Some(h) => write!(out, " {h:016x}"),
                        None => write!(out, " +{target:#x}"),
                    }.and_then(|_| write!(out, " {} args → {}", b[4], b[5]))
                }
                b'j' => write!(out, " → {:x}", i.operands() as i64 + i64::from(v as u32 as i32)),
                b'i' => write!(out, " → {:x}", i.operands() as i64 + i64::from(b[0] as i8)),
                b'S' => {
                    let (count, first) = (whole(&b[..4]) as usize, whole(&b[4..]) as usize);
                    let mut r = write!(out, " {count} →");
                    for c in 0..count.min(CASES) {
                        let Some(to) = u32_le(self.data, first + 4 * c) else { break };
                        r = write!(out, " {c}:{:x}", i.operands() as i64 + i64::from(to as i32));
                    }
                    if count > CASES { write!(out, " …") } else { r }
                }
                _ => {
                    let from = module.take().map(|m| self.module_text(m, names)).unwrap_or_default();
                    write!(out, " {from}{v}")
                }
            };
            k += size(kind);
        }
        if let Some(n) = note {
            let _ = write!(out, "  ; {n}");
        }
        out
    }

    /// "other:", or nothing for this script itself.
    fn module_text(&self, module: usize, names: &Names) -> String {
        match (module, self.modules.get(module)) {
            (0, _) => String::new(),
            (_, Some(m)) => format!("{}:", (names.hash)(m.name).unwrap_or_else(|| format!("{:08x}", m.name))),
            (m, None) => format!("module {m}:"),
        }
    }

    fn type_text(&self, t: u32, names: &Names) -> String {
        match self.modules.iter().position(|m| (m.types.0..m.types.1).contains(&t)) {
            Some(m) => format!("{}#{}", self.module_text(m, names), t - self.modules[m].types.0),
            None => format!("#{t}"),
        }
    }
}

fn whole(b: &[u8]) -> u64 {
    b.iter().rev().fold(0, |v, &x| v << 8 | u64::from(x))
}

/// Pushed numbers do not say whether they are floats: those that read as a
/// short one are noted as such.
fn as_float(v: u32) -> Option<String> {
    let f = f32::from_bits(v);
    let t = f.to_string();
    ((1e-4..1e6).contains(&f.abs()) && t.trim_start_matches('-').len() <= 8).then_some(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::{Module, KEY, SCALE, WORDS};

    fn push(code: &mut Vec<u8>, op: u16, operands: &[u8]) {
        let word = (0..=u16::MAX).find(|&x| x.wrapping_mul(WORDS) == op).unwrap();
        let inv = (0..=255u8).find(|&x| x.wrapping_mul(SCALE) == 1).unwrap();
        code.extend(word.to_le_bytes());
        code.extend(operands.iter().enumerate().map(|(k, &v)| v.wrapping_mul(inv) ^ if k < 8 { KEY[k] } else { KEY[k - 8] ^ 0x88 }));
    }

    #[test]
    fn lists_a_made_up_function() {
        let mut code = Vec::new();
        push(&mut code, 131, &[0x21]); // 0
        push(&mut code, 2, &[]); // 3
        push(&mut code, 160, &[4]); // 5, over the call
        push(&mut code, 134, &[1, 0x34, 0x12]); // 8
        push(&mut code, 46, &0x0bad_f00du32.to_le_bytes()); // d
        push(&mut code, 46, &2.5f32.to_bits().to_le_bytes()); // 13
        push(&mut code, 158, &[2, 0, 0, 0, 4, 0, 0, 0]); // 19
        push(&mut code, 139, &[0x60, 0x2b, 0xc1, 3, 2, 1]); // 23
        push(&mut code, 141, &[12, 0, 0, 0, 0]); // 2b
        push(&mut code, 136, &[2, 13, 0, 5]); // 32
        push(&mut code, 398, &[3, 54, 0, 0]); // 38
        push(&mut code, 144, &[]); // 3e
        let mut data = vec![0; 4];
        data.extend(8i32.to_le_bytes());
        data.extend((-27i32).to_le_bytes());
        let modules = vec![Module { name: 0, types: (0, 10) }, Module { name: 0xaabb_ccdd, types: (10, 20) }];
        let s = Script { name: 0, code: &code, data: &data, modules };
        let names = Names { native: &|t| (t == 0x03c1_2b60).then_some(0xfa50), hash: &|h| (h == 0x0bad_f00d).then(|| "thing".into()), key: &|_| None };
        let lines: Vec<String> = s.instructions().map(|i| format!("{:x} {}", i.at, s.text(i, &names))).collect();
        assert_eq!(lines, [
            "0 enter 2 args, 1 locals",
            "3 arg 0",
            "5 jump_if_not → b",
            "8 call aabbccdd:1234",
            "d int 0x0badf00d  ; thing",
            "13 int 0x40200000  ; 2.5",
            "19 switch 2 → 0:23 1:0",
            "23 native 000000000000fa50 2 args → 1",
            "2b cast aabbccdd:#2 0",
            "32 call_virtual 2 args aabbccdd:#3.5",
            "38 enter 3 args, 54 locals",
            "3e return",
        ]);
        assert!(s.is_readable());
        assert_eq!(s.functions().into_iter().collect::<Vec<_>>(), [0, 0x38]);
        assert!(s.constants().0.contains(&0x0bad_f00d));
        code.push(0);
        assert!(!Script { code: &code, ..Script::default() }.is_readable());
    }
}
