# Hypothesis 105: Few-shot leakage in the evaluation harness

Synthetic fixture, not a real experiment.

We suspect that our evaluation harness draws the document under test into its own few-shot prompt. Test: compare scores with and without the evaluated document in the few-shot pool.
