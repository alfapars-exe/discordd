Pod::Spec.new do |s|
  s.name = 'HiChatVault'
  s.version = '0.1.0'
  s.summary = 'The key vault of the HiChat phone app'
  s.homepage = 'https://github.com/alfapars-exe/discordd'
  s.license = 'AGPL-3.0-only'
  s.author = 'HiChat'
  s.source = { :path => '.' }
  s.platforms = { :ios => min_ios_version_supported }
  s.source_files = 'ios/*.{h,mm}'
  s.vendored_frameworks = 'ios/HiChatCore.xcframework'
  s.frameworks = 'Security', 'AVFoundation'
  install_modules_dependencies(s)
end
