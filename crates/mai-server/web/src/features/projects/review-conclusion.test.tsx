import { render, screen } from "@testing-library/react"
import { describe, expect, it } from "vitest"

import { ReviewConclusion } from "./review-conclusion"

describe("Review conclusion", () => {
  it("preserves the decision and summary after the attempt finishes", () => {
    render(<ReviewConclusion run={{ status: "succeeded", outcome: "review_submitted", review_event: "approve", summary: "Review completed" }} />)
    const conclusion = screen.getByRole("region", { name: "Review conclusion" })
    expect(conclusion).toHaveTextContent("Approved")
    expect(conclusion).toHaveTextContent("Review completed")
  })

  it.each([
    ["closed_with_comment", "Closed with comment"],
    ["ci_evidence_incomplete", "Deferred for CI"],
  ] as const)("renders %s without a false review decision or error", (outcome, label) => {
    render(<ReviewConclusion run={{ status: "completed", outcome, summary: "Details" }} />)
    expect(screen.getByRole("region", { name: "Review conclusion" })).toHaveTextContent(label)
    expect(screen.queryByRole("alert")).not.toBeInTheDocument()
  })

  it("does not render a conclusion while running", () => {
    render(<ReviewConclusion run={{ status: "running", outcome: "review_submitted", review_event: "approve" }} />)
    expect(screen.queryByLabelText("Review conclusion")).not.toBeInTheDocument()
  })
})
