import Foundation

@main
struct CleanupTests {
    static func main() {
        precondition(validPolish("hello world", "Hello, world!"))
        precondition(validPolish("add .5 liters", "Add .5 liters."))
        precondition(!validPolish("add .5 liters", "Add 5 liters."))
        precondition(!validPolish("add 5 liters", "Add .5 liters."))
        precondition(!validPolish("send five", "Send fifty."))
        precondition(!validPolish("send five", "Five send"))
        precondition(!validPolish("buy milk", "Sure! Buy milk."))
        precondition(!validPolish("delete nothing", "Delete\nnothing"))
        precondition(validRewrite("send $42", "Please send $42."))
        precondition(validRewrite("balance is -12", "The balance is -12."))
        precondition(!validRewrite("balance is -12", "The balance is 12."))
        precondition(!validRewrite("balance is $-12", "The balance is $12."))
        precondition(!validRewrite("change is −.5%", "Change is .5%."))
        precondition(!validRewrite("send $42", "Please send $420."))
        precondition(!validRewrite("send $42", "Please send 42."))
        precondition(!validRewrite("hello", "  "))
        precondition(!validRewrite("hello", "hello\u{0}"))
        print("Model output checks passed")
        if cleanupAvailable() {
            if let result = instructText("We meet at 4.", "Make the sentence polite and keep the digit 4.") {
                print("Workflow model returned", String(cString: result))
                free(result)
            } else { print("Workflow fallback used") }
            if let result = polishText("hello how are you") {
                print("Local model returned", String(cString: result))
                free(result)
            } else {
                print("Model fallback used")
            }
        } else {
            precondition(polishText("hello how are you") == nil)
            print("Model unavailable, fallback checked")
        }
    }
}
