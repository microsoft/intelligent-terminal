// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#include "precomp.h"
#include "../inc/CopilotResumeReport.h"
#include <winrt/Windows.Security.Cryptography.h>

namespace TerminalAppUnitTests
{
    namespace Resume = Microsoft::Terminal::CopilotResume;

    class CopilotResumeReportTests
    {
        TEST_CLASS(CopilotResumeReportTests);
        TEST_METHOD(ReportsActualIdentityWithoutChoosingOne);
        TEST_METHOD(RejectsUntrustedOrStaleReportsWithoutChangingIdentity);
        TEST_METHOD(AuthenticatedClearAndRejectionRetireOldIdentity);
        TEST_METHOD(StrictlyValidatesResumeArguments);
        TEST_METHOD(WireDecodingDoesNotAdmitAnotherProvider);
        TEST_METHOD(ActivityEvidenceCannotIdentifyResumeSession);

        static std::string _base64(const std::wstring_view text)
        {
            using namespace winrt::Windows::Security::Cryptography;
            return winrt::to_string(CryptographicBuffer::EncodeToBase64String(
                CryptographicBuffer::ConvertStringToBinary(text, BinaryStringEncoding::Utf8)));
        }

        static std::string _body(const std::wstring_view id)
        {
            return "pid=123:time=1000:argv=" + _base64(L"copilot") + "," + _base64(std::wstring{ L"--resume=" } + std::wstring{ id }) +
                   ":cwd=" + _base64(L"C:\\same cwd");
        }

        static std::string _sign(const std::string& body, const std::string_view token = "test-token")
        {
            return body + ":mac=" + Resume::Digest(body + ":" + std::string{ token });
        }
    };

    void CopilotResumeReportTests::ReportsActualIdentityWithoutChoosingOne()
    {
        Resume::Receiver first{ "test-token" };
        Resume::Receiver second{ "other-pane-token" };
        const auto report = _sign(_body(L"11111111-2222-4333-8444-555555555555"));
        const auto identity = first.Receive(report, 1000);
        VERIFY_IS_FALSE(second.Receive(report, 1000).has_value());
        VERIFY_IS_TRUE(identity.has_value());
        VERIFY_ARE_EQUAL(std::wstring{ L"11111111-2222-4333-8444-555555555555" }, identity->sessionId);
        VERIFY_ARE_EQUAL(std::wstring{ L"C:\\same cwd" }, identity->cwd);
        const auto replacement = first.Receive(_sign(_body(L"aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee")), 1000);
        VERIFY_ARE_EQUAL(std::wstring{ L"aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee" }, replacement->sessionId);
        const auto one = Resume::NewToken();
        const auto two = Resume::NewToken();
        VERIFY_ARE_EQUAL(size_t{ 64 }, one.size());
        VERIFY_ARE_NOT_EQUAL(one, two);
    }

    void CopilotResumeReportTests::RejectsUntrustedOrStaleReportsWithoutChangingIdentity()
    {
        Resume::Receiver receiver{ "test-token" };
        const auto body = _body(L"11111111-2222-4333-8444-555555555555");
        receiver.Receive(_sign(body), 1000);
        for (const auto& report : {
                 _sign("pid=123:time=1000:clear=1", "another-token"),
                 _sign("pid=123:time=939:clear=1"),
                 _sign("pid=123:time=1061:clear=1"),
                 _sign("pid=123:time=999:clear=1"),
                 _sign("pid=456:time=1000:clear=1"),
                 std::string(20000, 'a'),
                 _sign(body).substr(0, _sign(body).size() - 1) })
        {
            VERIFY_IS_FALSE(receiver.Receive(report, 1000).has_value());
        }
    }

    void CopilotResumeReportTests::AuthenticatedClearAndRejectionRetireOldIdentity()
    {
        for (const auto& suffix : { std::string{ ":need=unknown" }, std::string{ ":cwd=%%%" }, ":argv=" + _base64(L"copilot"), std::string{ ":clear=1" } })
        {
            Resume::Receiver receiver{ "test-token" };
            const auto body = _body(L"11111111-2222-4333-8444-555555555555");
            receiver.Receive(_sign(body), 1000);
            const auto result = receiver.Receive(_sign(body + suffix), 1000);
            VERIFY_IS_TRUE(result.has_value());
            VERIFY_IS_TRUE(result->sessionId.empty());
        }
        Resume::Receiver receiver{ "test-token" };
        receiver.Receive(_sign(_body(L"11111111-2222-4333-8444-555555555555")), 1000);
        VERIFY_IS_TRUE(receiver.Receive(_sign("pid=123:time=1000:clear=1"), 1000)->sessionId.empty());
    }

    void CopilotResumeReportTests::StrictlyValidatesResumeArguments()
    {
        for (const auto id : { L"", L"latest", L"pane-guid", L"../history", L"name", L"11111111-2222-4333-8444-55555555555g" })
        {
            Resume::Receiver receiver{ "test-token" };
            const auto result = receiver.Receive(_sign(_body(id)), 1000);
            VERIFY_IS_TRUE(result.has_value());
            VERIFY_IS_TRUE(result->sessionId.empty());
        }
        const auto args = _base64(L"copilot") + "," + _base64(L"--resume") + "," +
                          _base64(L"11111111-2222-4333-8444-555555555555");
        Resume::Receiver receiver{ "test-token" };
        VERIFY_IS_FALSE(receiver.Receive(_sign("pid=123:time=1000:argv=" + args), 1000)->sessionId.empty());
        auto invalidPadding = _base64(L"copilot");
        invalidPadding.pop_back(); // Remove one required padding character.
        const auto resumeWithoutId = _base64(L"--resume=");
        for (const auto& argv : { args + "," + _base64(L"--resume=aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee"),
                                  _base64(L"cmd.exe") + "," + _base64(L"--resume=11111111-2222-4333-8444-555555555555"),
                                  invalidPadding + "," + resumeWithoutId,
                                  "wA==," + resumeWithoutId, // Invalid UTF-8.
                                  _base64(L"copilot") + ",AA==" }) // NUL.
        {
            VERIFY_IS_TRUE(receiver.Receive(_sign("pid=123:time=1000:argv=" + argv), 1000)->sessionId.empty());
        }
    }

    void CopilotResumeReportTests::WireDecodingDoesNotAdmitAnotherProvider()
    {
        namespace Wire = Microsoft::Terminal::ProgramResume;
        const auto body = "pid=123:time=1000:argv=" + _base64(L"future-agent") + "," +
                          _base64(L"--resume=11111111-2222-4333-8444-555555555555") + ":cwd=" + _base64(L"C:\\same cwd");
        Wire::Receiver wire{ "test-token" };
        const auto decoded = wire.Receive(_sign(body), 1000);
        VERIFY_IS_TRUE(decoded.has_value());
        VERIFY_ARE_EQUAL(size_t{ 2 }, decoded->argv.size());
        VERIFY_ARE_EQUAL(std::wstring{ L"future-agent" }, decoded->argv.front());
        VERIFY_ARE_EQUAL(std::wstring{ L"C:\\same cwd" }, decoded->cwd);
        VERIFY_IS_TRUE(Resume::Admit(*decoded).sessionId.empty());
        Resume::Receiver copilot{ "test-token" };
        VERIFY_IS_TRUE(copilot.Receive(_sign(body), 1000)->sessionId.empty());

        // The wire layer does not impose Copilot's UUID rule either.
        Wire::Receiver nonUuid{ "test-token" };
        const auto unsupportedId = nonUuid.Receive(_sign(_body(L"future-provider-id")), 1000);
        VERIFY_ARE_EQUAL(size_t{ 2 }, unsupportedId->argv.size());
        VERIFY_IS_TRUE(Resume::Admit(*unsupportedId).sessionId.empty());
        VERIFY_IS_FALSE(wire.Receive(_sign(body, "another-token"), 1000).has_value());
    }

    void CopilotResumeReportTests::ActivityEvidenceCannotIdentifyResumeSession()
    {
        Resume::Receiver receiver{ "test-token" };
        // OSC 7501's task IDs and application labels are activity text, even
        // when they happen to look like a supported conversation identity.
        const std::string activity = "id=11111111-2222-4333-8444-555555555555:app=copilot:state=working";
        VERIFY_IS_FALSE(receiver.Receive(activity, 1000).has_value());
        VERIFY_IS_TRUE(receiver.Receive(_sign("pid=123:time=1000:" + activity), 1000)->sessionId.empty());
        VERIFY_IS_FALSE(receiver.Receive("\x1b]7501;" + activity + "\x1b\\", 1000).has_value());
    }
}
