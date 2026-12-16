UPDATE users
SET password_changed_at = now()
WHERE email = 'test@test.com';
