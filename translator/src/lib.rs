//! Native shader passes linked directly into the arm64 Ryujinx translator.
mod amp_decode;
mod attributes;
mod branches;
mod decoder;
mod folding;
mod header;
mod job;
mod lop3;
mod optimizer;
mod program;
mod registers;
mod simplify;
mod spirv;
mod spirv_types;
mod spv_dispatch;
mod ssa;
mod structured;
