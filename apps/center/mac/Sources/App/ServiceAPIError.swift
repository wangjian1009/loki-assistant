import Foundation

struct ServiceAPIErrorResponse: Decodable {
    let status: Int
    let error: ServiceAPIError
}

struct ServiceAPIError: Decodable {
    let source: String
    let code: String
    let message: String
}
