//! Integration tests for LaTeX math rendering (`render_latex` and `render_latex_token`).

use tui_highlight::{render_latex, render_latex_token};

#[test]
fn renders_inline_math_expressions() {
    assert_eq!(
        render_latex("x^2 + y^2 = z^2", false).as_deref(),
        Some("x² + y² = z²")
    );
    assert_eq!(
        render_latex(r"\alpha + \beta = \gamma", false).as_deref(),
        Some("α + β = γ")
    );
    assert_eq!(render_latex(r"\frac{a}{b}", false).as_deref(), Some("a/b"));
    assert_eq!(
        render_latex(r"\sqrt{x + 1}", false).as_deref(),
        Some("√(x + 1)")
    );
    assert_eq!(render_latex(r"\mathbb{R}^n", false).as_deref(), Some("ℝⁿ"));
}

#[test]
fn renders_display_fractions_and_limits() {
    let frac = render_latex(r"\frac{a + b}{c}", true).unwrap();
    let frac_lines: Vec<&str> = frac.lines().collect();
    assert_eq!(frac_lines.len(), 3, "{frac:?}");
    assert!(frac_lines[0].contains("a + b"), "{frac:?}");
    assert!(frac_lines[1].contains('─'), "{frac:?}");
    assert!(frac_lines[2].contains('c'), "{frac:?}");

    let sum = render_latex(r"\sum_{i=1}^{n} i", true).unwrap();
    assert!(sum.contains('∑'), "{sum:?}");
    assert!(sum.contains("i=1"), "{sum:?}");
    assert!(sum.contains('n'), "{sum:?}");
}

#[test]
fn renders_matrices_and_cases() {
    let matrix = render_latex(r"\begin{pmatrix} 1 & 2 \\ 3 & 4 \end{pmatrix}", true).unwrap();
    assert!(matrix.contains('1') && matrix.contains('4'), "{matrix:?}");
    assert!(matrix.lines().count() >= 2, "{matrix:?}");

    let cases = render_latex(r"\begin{cases} x & x \ge 0 \\ -x & x < 0 \end{cases}", true).unwrap();
    assert!(cases.contains('≥'), "{cases:?}");
    assert!(cases.contains("-x"), "{cases:?}");
}

#[test]
fn token_helper_handles_pending_and_raw() {
    assert_eq!(render_latex_token("$x^2$", false, true), "x²");
    assert_eq!(render_latex_token("$x^2$", false, false), "$x^2$");
    assert_eq!(render_latex_token("$x^2", false, true), "$x^2");
    assert_eq!(render_latex_token(r"\(x_0\)", false, true), "x₀");

    let block = render_latex_token("$$\n\\frac{1}{2}\n$$", true, true);
    assert!(block.contains('─'), "{block:?}");
    assert_eq!(
        render_latex_token("$$\n\\frac{1}{2}", true, true),
        "$$\n\\frac{1}{2}"
    );
}

#[test]
fn rejects_unsupported_latex_gracefully() {
    assert_eq!(
        render_latex(r"\begin{tikzpicture} x \end{tikzpicture}", true),
        None
    );
    assert_eq!(render_latex(r"\unknowncommand{x}", false), None);
}
